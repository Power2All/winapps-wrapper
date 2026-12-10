//! System side: winapps.conf, virsh, the QEMU guest agent, sysfs, nvidia-smi and the stats sampler.
use crate::container;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

// ---------------------------------------------------------------- winapps.conf

#[derive(Clone, Default)]
pub struct Conf {
    pub vals: HashMap<String, String>,
}

pub fn conf_path() -> PathBuf {
    home().join(".config/winapps/winapps.conf")
}

/// `KEY="value"` / `export KEY=value` -> (KEY, value with $HOME expanded). Comments and other lines -> None.
pub fn parse_line(line: &str) -> Option<(String, String)> {
    let l = line.trim();
    let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
    let (k, v) = l.split_once('=')?;
    if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let v = v.trim();
    let v = match v.chars().next() {
        Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or(""),
        _ => v.split_whitespace().next().unwrap_or(""),
    };
    let h = home().display().to_string();
    Some((k.into(), v.replace("${HOME}", &h).replace("$HOME", &h)))
}

impl Conf {
    pub fn load() -> Conf {
        let text = std::fs::read_to_string(conf_path()).unwrap_or_default();
        let conf = Conf { vals: text.lines().filter_map(parse_line).collect() };
        *ENGINE_ENV.write().unwrap() = ["DOCKER_HOST", "CONTAINER_HOST"]
            .iter()
            .filter_map(|k| conf.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect();
        conf
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.vals.get(k).map(String::as_str).filter(|v| !v.is_empty())
    }
    pub fn uri(&self) -> String {
        self.get("LIBVIRT_DEFAULT_URI").unwrap_or("qemu:///system").into()
    }
    /// WinApps' own default is docker.
    pub fn flavor(&self) -> &str {
        self.get("WAFLAVOR").unwrap_or("docker")
    }
    /// The tab name of the VM WinApps uses.
    pub fn wa_vm(&self) -> String {
        match self.flavor() {
            "libvirt" => self.get("VM_NAME").unwrap_or("RDPWindows").into(),
            f => container::label(f),
        }
    }
    /// The winapps-shareframe Looking Glass script, when configured and present.
    pub fn lg_script(&self) -> Option<PathBuf> {
        self.get("WA_LOOKINGGLASS")
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(|| Some(installed().join("shareframe/lookingglass.sh")).filter(|p| p.exists()))
    }
}

/// Values that would break winapps.conf's bash or compose.yaml's quoting.
pub fn safe_value(v: &str) -> bool {
    !v.chars().any(|c| matches!(c, '"' | '\\' | '$' | '`' | '\n'))
}

/// Sets KEY in winapps.conf (replacing its active line), or comments it out with None.
/// winapps.conf keys that must be exported for the programs WinApps (and this GUI) start.
pub const EXPORTED: [&str; 3] = ["LIBVIRT_DEFAULT_URI", "DOCKER_HOST", "CONTAINER_HOST"];

/// The engine connections (Docker's and Podman's hosts) for every command this GUI runs; empty = local.
static ENGINE_ENV: std::sync::RwLock<Vec<(String, String)>> = std::sync::RwLock::new(Vec::new());

pub fn conf_set(key: &str, value: Option<&str>) -> Result<(), String> {
    if !value.is_none_or(safe_value) {
        return Err(format!("{key}: \" \\ $ ` can't be used"));
    }
    // WAVIEWER is this GUI's own: an unmodified WinApps uses Looking Glass through its FREERDP_COMMAND setting,
    // set to winapps-shareframe's FreeRDP stand-in; RDP uses its patched xfreerdp (build-freerdp.sh) when built.
    if key == "WAVIEWER" {
        let cmd = if value == Some("looking-glass") {
            Conf::load().lg_script().and_then(|p| Some(p.parent()?.join("lg-freerdp")))
        } else {
            Some(patched_xfreerdp())
        };
        let cmd = cmd.filter(|p| p.exists()).map(|p| p.display().to_string());
        conf_set("FREERDP_COMMAND", cmd.as_deref())?;
    }
    let text = std::fs::read_to_string(conf_path()).unwrap_or_default();
    let mut out = Vec::new();
    let mut done = false;
    for line in text.lines() {
        if parse_line(line).is_some_and(|(k, _)| k == key) {
            let export = if line.trim_start().starts_with("export ") { "export " } else { "" };
            match value {
                Some(v) => out.push(format!("{export}{key}=\"{v}\"")),
                None => out.push(format!("# {line}")),
            }
            done = true;
        } else {
            out.push(line.to_string());
        }
    }
    if let (false, Some(v)) = (done, value) {
        let export = if EXPORTED.contains(&key) { "export " } else { "" };
        out.push(format!("{export}{key}=\"{v}\""));
    }
    if let Some(d) = conf_path().parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(conf_path(), out.join("\n") + "\n").map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- processes

pub fn run(prog: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(prog)
        .args(args)
        .envs(ENGINE_ENV.read().unwrap().clone())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into())
    } else {
        let err = String::from_utf8_lossy(&o.stderr);
        let err = if err.trim().is_empty() { String::from_utf8_lossy(&o.stdout) } else { err };
        Err(err.trim().trim_start_matches("error: ").into())
    }
}

pub fn virsh(uri: &str, args: &[&str]) -> Result<String, String> {
    run("virsh", &[&["-c", uri], args].concat())
}

/// attach-device / detach-device with an XML snippet.
pub fn virsh_xml(uri: &str, verb: &str, vm: &str, xml: &str, flag: &str) -> Result<String, String> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let f = std::env::temp_dir().join(format!("winapps-gui-{}-{n}.xml", std::process::id()));
    std::fs::write(&f, xml).map_err(|e| e.to_string())?;
    let r = virsh(uri, &[verb, vm, &f.to_string_lossy(), flag]);
    let _ = std::fs::remove_file(f);
    r
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('\'', "&apos;").replace('"', "&quot;")
}

/// Starts a process detached from the GUI (reaped by a thread so no zombie is left).
pub fn spawn(cmd: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<(), String> {
    let mut c = Command::new(cmd)
        .args(args)
        .envs(ENGINE_ENV.read().unwrap().clone())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || c.wait());
    Ok(())
}

pub fn has(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// Runs an interactive shell command in a terminal window.
pub fn in_terminal(cmd: &str) -> Result<(), String> {
    let script = format!("{cmd}; echo; read -rp 'Finished. Press Enter to close.' _");
    let env_term = std::env::var("TERMINAL").unwrap_or_default();
    let terms = [
        (env_term.as_str(), "-e"),
        ("konsole", "-e"),
        ("kitty", "--"),
        ("alacritty", "-e"),
        ("foot", "--"),
        ("wezterm", "start"),
        ("gnome-terminal", "--"),
        ("xterm", "-e"),
    ];
    let (t, flag) = terms.iter().find(|(t, _)| !t.is_empty() && has(t)).ok_or("no terminal emulator found (set $TERMINAL)")?;
    spawn(t, &[flag, "bash", "-c", &script])
}

/// Single-quotes a path for bash.
pub fn sq(p: impl AsRef<Path>) -> String {
    format!("'{}'", p.as_ref().display().to_string().replace('\'', r"'\''"))
}

// ---------------------------------------------------------------- guest agent

pub fn agent(uri: &str, vm: &str, cmd: Value) -> Result<Value, String> {
    let out = virsh(uri, &["qemu-agent-command", vm, &cmd.to_string()])?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    Ok(v["return"].clone())
}

/// Clean shutdown, wait until off, start: what config changes (CPU, memory) need; a reboot keeps the old QEMU.
pub fn power_cycle(uri: &str, vm: &str) -> Result<String, String> {
    virsh(uri, &["shutdown", vm])?;
    for _ in 0..180 {
        std::thread::sleep(Duration::from_secs(1));
        if virsh(uri, &["domstate", vm])?.trim() == "shut off" {
            virsh(uri, &["start", vm])?;
            return Ok("restarted with the new settings".into());
        }
    }
    Err("Windows didn't shut down within 3 minutes; nothing was forced. The settings apply at the next boot.".into())
}

/// Runs a program in Windows as SYSTEM (the guest agent's account) and waits up to `timeout` for its exit code.
pub fn guest_run(uri: &str, vm: &str, path: &str, args: &[String], timeout: Duration) -> Result<i64, String> {
    guest_output(uri, vm, path, args, timeout).map(|(code, _)| code)
}

/// Like guest_run, also returning the program's stdout.
pub fn guest_output(uri: &str, vm: &str, path: &str, args: &[String], timeout: Duration) -> Result<(i64, String), String> {
    let ret = agent(uri, vm, json!({"execute":"guest-exec","arguments":{"path":path,"arg":args,"capture-output":true}}))?;
    let pid = ret["pid"].as_i64().ok_or("guest-exec gave no pid")?;
    let t0 = Instant::now();
    // (the agent answers slowly or not at all for a while when Windows is busy, e.g. while a GPU driver is swapped:
    // only an agent gone for 2 minutes in a row is an error)
    let mut unreachable: Option<(Instant, String)> = None;
    while t0.elapsed() < timeout {
        std::thread::sleep(Duration::from_secs(1));
        let st = match agent(uri, vm, json!({"execute":"guest-exec-status","arguments":{"pid":pid}})) {
            Ok(st) => {
                unreachable = None;
                st
            }
            Err(e) => {
                let since = unreachable.get_or_insert_with(|| (Instant::now(), String::new()));
                since.1 = e;
                if since.0.elapsed() > Duration::from_secs(120) {
                    return Err(format!("the guest agent stopped answering while {path} ran: {}", since.1));
                }
                continue;
            }
        };
        if st["exited"].as_bool() == Some(true) {
            let out = String::from_utf8_lossy(&unb64(st["out-data"].as_str().unwrap_or(""))).into_owned();
            return Ok((st["exitcode"].as_i64().unwrap_or(-1), out));
        }
    }
    Err(format!("{path} still running after {}s", timeout.as_secs()))
}

/// The vGPU's memory limit in Windows: the ShareFrame driver's GpuMemoryLimitMB (None: not set, the driver takes
/// what the host reports), and the GPU's driver name.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuMem {
    pub mb: Option<u32>,
    pub driver: String,
}

/// Reads GpuMemoryLimitMB, or first sets it (Some(Some(mb))) or removes it (Some(None)). Same key as ShareFrame's
/// gpu-driver.ps1: the driver key of the virtio GPU (VEN_1AF4&DEV_1050). Windows applies it at the next restart.
pub fn gpu_mem(uri: &str, vm: &str, set: Option<Option<u32>>) -> Result<GpuMem, String> {
    let mut script = String::from(
        r"$d = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -match 'VEN_1AF4&DEV_1050' } |
    Sort-Object -Property Present -Descending | Select-Object -First 1
if (-not $d) { 'error=no virtio GPU in Windows'; exit }
$k = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\' + (Get-ItemProperty ('HKLM:\SYSTEM\CurrentControlSet\Enum\' + $d.InstanceId)).Driver
",
    );
    match set {
        Some(Some(mb)) => script += &format!("Set-ItemProperty $k -Name GpuMemoryLimitMB -Value {} -Type DWord\n", mb.clamp(512, 65536)),
        Some(None) => script += "Remove-ItemProperty $k -Name GpuMemoryLimitMB -ErrorAction SilentlyContinue\n",
        None => {}
    }
    script += "'mb=' + (Get-ItemProperty $k -Name GpuMemoryLimitMB -ErrorAction SilentlyContinue).GpuMemoryLimitMB\n'driver=' + (Get-ItemProperty $k).DriverDesc\n";
    let out = guest_ps(uri, vm, &script, Duration::from_secs(60))?;
    let get = |k: &str| out.lines().find_map(|l| l.trim().strip_prefix(k).map(str::to_string));
    if let Some(e) = get("error=") {
        return Err(e);
    }
    Ok(GpuMem { mb: get("mb=").and_then(|v| v.parse().ok()), driver: get("driver=").ok_or_else(|| format!("unexpected output: {}", out.trim()))? })
}

/// Runs a PowerShell script in Windows as SYSTEM and returns its output.
pub fn guest_ps(uri: &str, vm: &str, script: &str, timeout: Duration) -> Result<String, String> {
    // -EncodedCommand (UTF-16LE base64): no quoting rules between here and PowerShell
    let enc = b64(&script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
    let ps = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
    let args = ["-NoProfile", "-NonInteractive", "-EncodedCommand", &enc].map(String::from);
    guest_output(uri, vm, ps, &args, timeout).map(|(_, out)| out)
}

pub fn unb64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let v: Vec<u8> = s.bytes().filter_map(val).collect();
    v.chunks(4)
        .flat_map(|c| {
            let n = c.iter().enumerate().fold(0u32, |n, (i, &x)| n | (x as u32) << (18 - 6 * i));
            [(n >> 16) as u8, (n >> 8) as u8, n as u8].into_iter().take(c.len().saturating_sub(1))
        })
        .collect()
}

pub fn b64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// Copies a host file into Windows through the guest agent (no network or RDP share needed).
// ponytail: one virsh process per 90 KB chunk (a single argv string must stay < 128 KB): ~30 s for 50 MB.
// Talk to libvirt directly (virt crate) if that gets too slow.
pub fn copy_to_guest(uri: &str, vm: &str, src: &Path, dst: &str, progress: impl Fn(f32)) -> Result<(), String> {
    let data = std::fs::read(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let h = agent(uri, vm, json!({"execute":"guest-file-open","arguments":{"path":dst,"mode":"wb"}}))?;
    let mut res = Ok(());
    let n = data.chunks(90_000).len().max(1);
    for (i, c) in data.chunks(90_000).enumerate() {
        res = agent(uri, vm, json!({"execute":"guest-file-write","arguments":{"handle":h,"buf-b64":b64(c)}})).map(drop);
        if res.is_err() {
            break;
        }
        progress((i + 1) as f32 / n as f32);
    }
    let _ = agent(uri, vm, json!({"execute":"guest-file-close","arguments":{"handle":h}}));
    res
}

/// The virtio-win driver ISO: the distribution's, or the one winapps-shareframe's setup-vm.sh downloaded.
pub fn virtio_iso() -> Option<PathBuf> {
    let sys = PathBuf::from("/usr/share/virtio-win/virtio-win.iso");
    if sys.exists() {
        return Some(sys);
    }
    std::fs::read_dir(home().join(".cache/winapps-shareframe/dl"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("virtio-win-") && n.to_string_lossy().ends_with(".iso")))
        .max()
}

/// Installs the VirtIO balloon driver and its stats service in Windows, so Windows reports its own memory use.
pub fn install_balloon(uri: &str, vm: &str, os: &str) -> Result<String, String> {
    let iso = virtio_iso().ok_or("no virtio-win ISO (/usr/share/virtio-win/virtio-win.iso or ~/.cache/winapps-shareframe/dl)")?;
    let tmp = std::env::temp_dir().join(format!("winapps-gui-balloon-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let r = (|| {
        let ver = [("Server 2025", "2k25"), ("Server 2022", "2k22"), ("Server 2019", "2k19"), ("Server 2016", "2k16"), ("Windows 11", "w11")]
            .iter()
            .find(|(k, _)| os.contains(k))
            .map_or("w10", |(_, v)| v);
        const FILES: [&str; 4] = ["balloon.inf", "balloon.sys", "balloon.cat", "blnsvr.exe"];
        // 7z, not bsdtar: it follows the ISO's hard links (w11 -> 2k25) without extracting their targets
        let out = format!("-o{}", tmp.display());
        let want: Vec<String> = FILES.iter().map(|f| format!("Balloon/{ver}/amd64/{f}")).collect();
        let mut args = vec!["e", "-y", &out, iso.to_str().unwrap_or_default()];
        args.extend(want.iter().map(String::as_str));
        run("7z", &args)?;
        let src = tmp.clone();
        // no spaces: guest-exec doesn't quote arguments
        let dst = r"C:\ProgramData\VirtIO\Balloon";
        guest_run(uri, vm, r"C:\Windows\System32\cmd.exe", &["/c".into(), "mkdir".into(), dst.into()], Duration::from_secs(30))?;
        for f in FILES {
            copy_to_guest(uri, vm, &src.join(f), &format!(r"{dst}\{f}"), |_| {})?;
        }
        let args = ["/add-driver".to_string(), format!(r"{dst}\balloon.inf"), "/install".into()];
        match guest_run(uri, vm, r"C:\Windows\System32\pnputil.exe", &args, Duration::from_secs(120))? {
            0 | 3010 => {}
            c => return Err(format!("pnputil exited with {c}")),
        }
        match guest_run(uri, vm, &format!(r"{dst}\blnsvr.exe"), &["-i".into()], Duration::from_secs(60))? {
            0 => Ok(format!("installed ({ver}); Windows' memory use shows within seconds")),
            c => Err(format!("blnsvr -i exited with {c}")),
        }
    })();
    let _ = run("chmod", &["-R", "u+w", &tmp.to_string_lossy()]);
    let _ = std::fs::remove_dir_all(&tmp);
    r
}

// ---------------------------------------------------------------- USB

/// A USB device plugged into the host.
#[derive(Clone, Debug, PartialEq)]
pub struct HostUsb {
    pub vid: u16,
    pub pid: u16,
    pub bus: u32,
    pub dev: u32,
    /// sysfs name = physical port path, e.g. "3-2.1" (stable while it stays in that port)
    pub port: String,
    pub name: String,
    /// Identity that tells identical devices apart: vendor:product + serial number, or + port when there is no
    /// usable serial (none, or shared by two plugged-in devices).
    pub key: String,
}

pub fn host_usb() -> Vec<HostUsb> {
    let mut out = Vec::new();
    let mut serials: Vec<String> = Vec::new();
    for e in std::fs::read_dir("/sys/bus/usb/devices").into_iter().flatten().flatten() {
        let p = e.path();
        let get = |f: &str| std::fs::read_to_string(p.join(f)).ok().map(|s| s.trim().to_string());
        let (Some(v), Some(pr)) = (get("idVendor"), get("idProduct")) else { continue };
        if get("bDeviceClass").as_deref() == Some("09") {
            continue;
        }
        let (Ok(vid), Ok(pid)) = (u16::from_str_radix(&v, 16), u16::from_str_radix(&pr, 16)) else { continue };
        let port = e.file_name().to_string_lossy().to_string();
        let name = [get("manufacturer"), get("product")].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let serial = get("serial").filter(|s| s.chars().any(|c| c != '0' && c != ' '));
        let key = match &serial {
            Some(s) => format!("{vid:04x}:{pid:04x}:{s}"),
            None => format!("{vid:04x}:{pid:04x}@{port}"),
        };
        serials.push(key.clone());
        out.push(HostUsb {
            vid,
            pid,
            bus: get("busnum").and_then(|s| s.parse().ok()).unwrap_or(0),
            dev: get("devnum").and_then(|s| s.parse().ok()).unwrap_or(0),
            name: if name.is_empty() { format!("{vid:04x}:{pid:04x}") } else { name },
            port,
            key,
        });
    }
    for h in &mut out {
        if serials.iter().filter(|k| **k == h.key).count() > 1 {
            h.key = format!("{:04x}:{:04x}@{}", h.vid, h.pid, h.port);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.port.cmp(&b.port)));
    out
}

/// A USB device hooked to a VM: libvirt hostdev (vendor:product, + host address when it had to pick one of
/// several identical devices) or, in a container, the QEMU device id this app gave it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Attached {
    pub vid: u16,
    pub pid: u16,
    pub addr: Option<(u32, u32)>,
    pub qid: Option<String>,
}

impl Attached {
    pub fn matches(&self, key: &str, vid: u16, pid: u16, host: &[HostUsb]) -> bool {
        if let Some(q) = &self.qid {
            return *q == container::qemu_id(key);
        }
        (self.vid, self.pid) == (vid, pid)
            && self.addr.is_none_or(|(b, d)| host.iter().any(|h| h.bus == b && h.dev == d && h.key == key))
    }
    /// The identity of a device found in a VM's XML.
    pub fn key(&self, host: &[HostUsb]) -> String {
        let same: Vec<_> = host.iter().filter(|h| (h.vid, h.pid) == (self.vid, self.pid)).collect();
        match self.addr {
            Some((b, d)) => same.iter().find(|h| h.bus == b && h.dev == d).map(|h| h.key.clone()),
            None if same.len() == 1 => Some(same[0].key.clone()),
            None => None,
        }
        .unwrap_or_else(|| format!("{:04x}:{:04x}", self.vid, self.pid))
    }
    pub fn xml(&self) -> String {
        let addr = self.addr.map_or(String::new(), |(b, d)| format!("<address bus='{b}' device='{d}'/>"));
        // startupPolicy='optional': the VM still starts when the device isn't plugged in.
        format!(
            "<hostdev mode='subsystem' type='usb' managed='yes'><source startupPolicy='optional'>\
             <vendor id='0x{:04x}'/><product id='0x{:04x}'/>{addr}</source></hostdev>",
            self.vid, self.pid
        )
    }
}

fn attr<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let r = &s[s.find(prefix)? + prefix.len()..];
    r.split(['\'', '"']).next()
}

/// USB host devices in a domain XML.
pub fn usb_in_xml(xml: &str) -> Vec<Attached> {
    xml.split("<hostdev")
        .skip(1)
        .filter_map(|b| {
            let b = b.split("</hostdev>").next()?;
            if !b.contains("type='usb'") {
                return None;
            }
            // only <source>: the <address> after it is the guest-side port
            let src = b.split("<source").nth(1)?.split("</source>").next()?;
            let hex = |p| u16::from_str_radix(attr(src, p)?.trim_start_matches("0x"), 16).ok();
            let num = |p| attr(src, p)?.parse::<u32>().ok();
            Some(Attached {
                vid: hex("<vendor id='")?,
                pid: hex("<product id='")?,
                addr: num(" bus='").zip(num(" device='")),
                qid: None,
            })
        })
        .collect()
}

// ---------------------------------------------------------------- live statistics

pub const HIST: usize = 120;

#[derive(Clone, Default)]
pub struct Hist(pub VecDeque<f32>);
impl Hist {
    pub fn push(&mut self, v: f32) {
        if self.0.len() == HIST {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }
    pub fn last(&self) -> f32 {
        self.0.back().copied().unwrap_or(0.0)
    }
}

#[derive(Clone, Default)]
pub struct Disk {
    pub dev: String,
    pub path: String,
    pub capacity: u64,
    pub allocation: u64,
}

#[derive(Clone, Default)]
pub struct Fs {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

#[derive(Clone, Default)]
pub struct Gpu {
    pub name: String,
    pub host_util: f32,
    pub vram_total_mb: f32,
    /// None: per-process numbers unavailable (non-NVIDIA); the card shows the host's total.
    pub vm_util: Option<f32>,
    pub vm_vram_mb: f32,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub name: String,
    pub time: String,
    pub state: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Kind {
    #[default]
    Libvirt,
    Docker,
    Podman,
}

impl Kind {
    pub fn flavor(self) -> &'static str {
        match self {
            Kind::Libvirt => "libvirt",
            Kind::Docker => "docker",
            Kind::Podman => "podman",
        }
    }
    pub fn is_container(self) -> bool {
        self != Kind::Libvirt
    }
}

#[derive(Clone, Default)]
pub struct Vm {
    pub name: String,
    pub kind: Kind,
    /// libvirt state numbers: 0 not created, 1 running, 3 paused, 4 shutting down, 5 off, 6 crashed, 7 suspended
    pub state: i64,
    pub vcpus: u64,
    pub mem_max: u64,
    pub mem_used: u64,
    pub mem_total: u64,
    /// where the memory numbers come from
    pub mem_note: &'static str,
    pub cpu: Hist,
    pub mem: Hist,
    pub gpu: Hist,
    pub gpu_info: Option<Gpu>,
    /// `gpu` holds Windows' own vGPU usage (its GPU engine counters) instead of nvidia-smi's per-process numbers
    pub gpu_guest: bool,
    pub disk_rd: Hist,
    pub disk_wr: Hist,
    pub net_rx: Hist,
    pub net_tx: Hist,
    pub disks: Vec<Disk>,
    pub fs: Vec<Fs>,
    pub os: String,
    pub ip: String,
    pub usb_live: Vec<Attached>,
    pub usb_config: Vec<Attached>,
    pub gl: bool,
    pub autostart: bool,
    pub snapshots: Vec<Snapshot>,
    /// virtiofs shares: (host folder, tag)
    pub shares: Vec<(String, String)>,
    pub shared_mem: bool,
    /// Looking Glass over the kvmfr module (winapps-shareframe's kvmfr.sh): configured / in use by the running VM
    pub kvmfr: bool,
    pub kvmfr_live: bool,
    /// set up for the ShareFrame vGPU at the next boot (gpu-host-setup.sh libvirt --venus --patched-virgl)
    pub vgpu_host: bool,
}

impl Vm {
    pub fn running(&self) -> bool {
        self.state == 1
    }
    /// Shut down (or never started / crashed): settings that take effect at boot may change.
    pub fn off(&self) -> bool {
        matches!(self.state, 0 | 5 | 6)
    }
    pub fn state_text(&self) -> &'static str {
        match self.state {
            0 => "Not created",
            1 => "Running",
            2 => "Blocked",
            3 => "Paused",
            4 => "Shutting down",
            5 => "Off",
            6 => "Crashed",
            7 => "Suspended",
            _ => "Unknown",
        }
    }
}

#[derive(Default)]
pub struct Shared {
    pub vms: Vec<Vm>,
    pub host_usb: Vec<HostUsb>,
    pub error: Option<String>,
}

fn domstats(uri: &str) -> Result<Vec<(String, HashMap<String, String>)>, String> {
    let out = virsh(uri, &["domstats", "--state", "--cpu-total", "--balloon", "--vcpu", "--block", "--interface"])?;
    let mut all: Vec<(String, HashMap<String, String>)> = Vec::new();
    for line in out.lines() {
        if let Some(n) = line.strip_prefix("Domain: ") {
            all.push((n.trim_matches('\'').into(), HashMap::new()));
        } else if let (Some(last), Some((k, v))) = (all.last_mut(), line.trim().split_once('=')) {
            last.1.insert(k.into(), v.into());
        }
    }
    Ok(all)
}

/// `root` and all its descendant processes.
pub fn descendants(root: u32) -> HashSet<u32> {
    let mut parent: Vec<(u32, u32)> = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        if let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) {
            // "pid (comm) state ppid ..." - comm may contain spaces, so split after the last ')'
            if let Some(pp) = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)?.parse().ok()) {
                parent.push((pid, pp));
            }
        }
    }
    let mut set: HashSet<u32> = HashSet::from([root]);
    loop {
        let before = set.len();
        for (p, pp) in &parent {
            if set.contains(pp) {
                set.insert(*p);
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

pub fn cmdline(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into())
        .collect()
}

/// The QEMU process libvirt started for a domain.
fn libvirt_qemu(name: &str) -> Option<u32> {
    let needle = format!("guest={name},");
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .find(|p| cmdline(*p).iter().any(|a| a.starts_with(&needle)))
}

/// Host GPU totals + per-pid (sm %, VRAM MB). NVIDIA via nvidia-smi, else amdgpu's sysfs totals.
fn gpu_sample() -> Option<(Gpu, HashMap<u32, (f32, f32)>)> {
    if let Ok(q) = run("nvidia-smi", &["--query-gpu=name,utilization.gpu,memory.total", "--format=csv,noheader,nounits"]) {
        let f: Vec<&str> = q.lines().next()?.split(", ").collect();
        let g = Gpu {
            name: f.first()?.to_string(),
            host_util: f.get(1)?.trim().parse().unwrap_or(0.0),
            vram_total_mb: f.get(2)?.trim().parse().unwrap_or(0.0),
            ..Default::default()
        };
        // pmon's columns vary per driver version: find them by the header.
        let mut per = HashMap::new();
        if let Ok(text) = run("nvidia-smi", &["pmon", "-c", "1", "-s", "um"]) {
            let mut lines = text.lines();
            let hdr: Vec<&str> = lines.next().unwrap_or("").trim_start_matches('#').split_whitespace().collect();
            let col = |n: &str| hdr.iter().position(|h| *h == n);
            if let (Some(cp), Some(cs), Some(cf)) = (col("pid"), col("sm"), col("fb")) {
                for l in lines.filter(|l| !l.starts_with('#')) {
                    let w: Vec<&str> = l.split_whitespace().collect();
                    let num = |i: usize| w.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    if let Some(Ok(pid)) = w.get(cp).map(|s| s.parse::<u32>()) {
                        let e = per.entry(pid).or_insert((0.0, 0.0));
                        e.0 += num(cs);
                        e.1 += num(cf);
                    }
                }
            }
        }
        return Some((g, per));
    }
    for e in std::fs::read_dir("/sys/class/drm").ok()?.flatten() {
        let d = e.path().join("device");
        if let Ok(b) = std::fs::read_to_string(d.join("gpu_busy_percent")) {
            let rd = |f: &str| std::fs::read_to_string(d.join(f)).ok()?.trim().parse::<f32>().ok();
            return Some((
                Gpu {
                    name: "GPU (amdgpu)".into(),
                    host_util: b.trim().parse().unwrap_or(0.0),
                    vram_total_mb: rd("mem_info_vram_total").unwrap_or(0.0) / 1048576.0,
                    ..Default::default()
                },
                HashMap::new(),
            ));
        }
    }
    None
}

fn disk_targets(xml: &str) -> HashSet<String> {
    xml.split("<disk ")
        .skip(1)
        .filter(|b| b.contains("device='disk'"))
        .filter_map(|b| attr(b, "<target dev='").map(String::from))
        .collect()
}

fn shares_in_xml(xml: &str) -> Vec<(String, String)> {
    xml.split("<filesystem")
        .skip(1)
        .filter_map(|b| {
            let b = b.split("</filesystem>").next()?;
            Some((attr(b, "<source dir='")?.into(), attr(b, "<target dir='")?.into()))
        })
        .collect()
}

pub fn share_xml(dir: &str, tag: &str) -> String {
    format!(
        "<filesystem type='mount' accessmode='passthrough'><driver type='virtiofs'/><source dir='{}'/><target dir='{}'/></filesystem>",
        xml_escape(dir),
        xml_escape(tag)
    )
}

fn parse_snapshots(text: &str) -> Vec<Snapshot> {
    text.lines()
        .skip_while(|l| !l.trim_start().starts_with("---"))
        .skip(1)
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            (w.len() >= 3).then(|| Snapshot { name: w[0].into(), time: w[1..w.len() - 1].join(" "), state: w[w.len() - 1].into() })
        })
        .collect()
}

fn parse_guestinfo(text: &str, vm: &mut Vm) {
    let kv: HashMap<&str, &str> =
        text.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim(), v.trim())).collect();
    vm.os = kv.get("os.pretty-name").or(kv.get("os.name")).unwrap_or(&"").to_string();
    let n: usize = kv.get("fs.count").and_then(|s| s.parse().ok()).unwrap_or(0);
    vm.fs = (0..n)
        .filter_map(|i| {
            let g = |k: &str| kv.get(format!("fs.{i}.{k}").as_str()).copied();
            // drive letters only: skip "System Reserved" and other unlettered partitions
            g("mountpoint").filter(|m| m.as_bytes().get(1) == Some(&b':'))?;
            Some(Fs {
                mount: g("mountpoint")?.into(),
                used: g("used-bytes")?.parse().ok()?,
                total: g("total-bytes")?.parse().ok()?,
            })
        })
        .collect();
}

fn parse_ip(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.contains("ipv4"))
        .and_then(|l| l.split_whitespace().last())
        .map(|a| a.split('/').next().unwrap_or(a).to_string())
}

/// Counters for rates: cpu ns, disk read, disk write, net rx, net tx (bytes); and the root pid for GPU numbers.
pub type Raw = ([u64; 5], u32);

fn sample_libvirt(uri: &str, vm: &mut Vm, m: &HashMap<String, String>, slow: bool, autostart: &str, balloon: &mut HashSet<String>) -> Option<Raw> {
    let name = vm.name.clone();
    let num = |k: &str| m.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    vm.kind = Kind::Libvirt;
    vm.state = num("state.state") as i64;
    vm.vcpus = num("vcpu.current").max(num("vcpu.maximum"));
    vm.mem_max = num("balloon.maximum") * 1024;
    vm.autostart = autostart.lines().any(|l| l.trim() == name);
    let inactive = virsh(uri, &["dumpxml", "--inactive", &name]).unwrap_or_default();
    vm.usb_config = usb_in_xml(&inactive);
    vm.shares = shares_in_xml(&inactive);
    vm.shared_mem = inactive.contains("<access mode='shared'/>");
    vm.kvmfr = inactive.contains("mem-path=/dev/kvmfr");
    vm.vgpu_host = inactive.contains("accel3d='yes'") && inactive.contains("name='venus'") && inactive.contains("/shareframe-vgpu/");
    let live = if vm.running() { virsh(uri, &["dumpxml", &name]).unwrap_or_default() } else { inactive };
    vm.usb_live = if vm.state == 5 { vec![] } else { usb_in_xml(&live) };
    vm.kvmfr_live = vm.running() && live.contains("mem-path=/dev/kvmfr");
    vm.gl = live.contains("-gl'") || live.contains("accel3d='yes'") || live.contains("<gl enable='yes'");
    if slow || vm.snapshots.is_empty() {
        vm.snapshots = virsh(uri, &["snapshot-list", &name]).map(|t| parse_snapshots(&t)).unwrap_or_default();
    }

    let targets = disk_targets(&live);
    let blocks: Vec<u64> = (0..num("block.count")).filter(|i| m.get(&format!("block.{i}.name")).is_some_and(|n| targets.contains(n))).collect();
    vm.disks = blocks
        .iter()
        .map(|i| Disk {
            dev: m[&format!("block.{i}.name")].clone(),
            path: m.get(&format!("block.{i}.path")).cloned().unwrap_or_default(),
            capacity: num(&format!("block.{i}.capacity")),
            // What the image takes on the host. While the VM runs, domstats' "allocation" is the highest offset
            // written in it (for a qcow2 Windows has written near its end, the whole size) and "physical" the space it
            // really uses; while it's off, "allocation" is that space and "physical" the file's size.
            allocation: match vm.running() {
                true => Some(num(&format!("block.{i}.physical"))).filter(|&p| p > 0).unwrap_or_else(|| num(&format!("block.{i}.allocation"))),
                false => num(&format!("block.{i}.allocation")),
            },
        })
        .collect();
    if !vm.running() {
        balloon.remove(&name);
        return None;
    }

    let rd: u64 = blocks.iter().map(|i| num(&format!("block.{i}.rd.bytes"))).sum();
    let wr: u64 = blocks.iter().map(|i| num(&format!("block.{i}.wr.bytes"))).sum();
    let rx: u64 = (0..num("net.count")).map(|i| num(&format!("net.{i}.rx.bytes"))).sum();
    let tx: u64 = (0..num("net.count")).map(|i| num(&format!("net.{i}.tx.bytes"))).sum();

    // Windows reports its memory only after a stats period is set.
    if !m.contains_key("balloon.unused") && balloon.insert(name.clone()) {
        let _ = virsh(uri, &["dommemstat", &name, "--period", "2", "--live"]);
    }
    if m.contains_key("balloon.unused") && m.contains_key("balloon.available") {
        vm.mem_used = num("balloon.available").saturating_sub(num("balloon.unused")) * 1024;
        vm.mem_total = num("balloon.available") * 1024;
        vm.mem_note = " in Windows";
    } else {
        vm.mem_used = num("balloon.rss") * 1024;
        vm.mem_total = num("balloon.current") * 1024;
        vm.mem_note = " · QEMU (no balloon driver)";
    }

    // Through the guest agent: slower, so every 5 s.
    if slow {
        if let Ok(t) = virsh(uri, &["guestinfo", &name, "--os", "--filesystem"]) {
            parse_guestinfo(&t, vm);
        }
        vm.ip = virsh(uri, &["domifaddr", &name])
            .ok()
            .and_then(|t| parse_ip(&t))
            .or_else(|| virsh(uri, &["domifaddr", &name, "--source", "agent"]).ok().and_then(|t| parse_ip(&t)))
            .unwrap_or_default();
    }
    Some(([num("cpu.time"), rd, wr, rx, tx], libvirt_qemu(&name).unwrap_or(0)))
}

/// typeperf CSV of "\\GPU Engine(*)\\Utilization Percentage" -> per row the busiest engine's % (as Task Manager
/// shows it: per engine the sum over processes).
fn parse_typeperf(csv: &str) -> Vec<f32> {
    let mut lines = csv.lines().map(|l| l.trim().trim_matches('"')).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else { return vec![] };
    // instance "pid_123_luid_0x0_0x8D66_phys_0_eng_0_engtype_3D" -> engine "luid_0x0_0x8D66_phys_0_eng_0_engtype_3D"
    let engines: Vec<String> = header
        .split("\",\"")
        .skip(1)
        .map(|c| c.split_once("luid_").map_or(c, |(_, r)| r).split(')').next().unwrap_or("").to_string())
        .collect();
    lines
        .map(|row| {
            let mut per: HashMap<&str, f32> = HashMap::new();
            for (e, v) in engines.iter().zip(row.split("\",\"").skip(1)) {
                *per.entry(e).or_default() += v.trim().parse::<f32>().unwrap_or(0.0);
            }
            per.values().copied().fold(0.0, f32::max).min(100.0)
        })
        .collect()
}

/// Windows' vGPU usage through the guest agent: one typeperf run collects 5 one-second samples; it's started
/// here and collected on a later tick, so the sampler never waits for it.
/// `pending`: Ok(guest pid) running, Err(time) agent unavailable - retry after that.
fn guest_gpu(uri: &str, vm: &str, pending: &mut HashMap<String, Result<i64, Instant>>) -> Option<Vec<f32>> {
    let mut out = None;
    match pending.get(vm) {
        Some(Err(retry)) if Instant::now() < *retry => return None,
        Some(Ok(pid)) => {
            let st = agent(uri, vm, json!({"execute":"guest-exec-status","arguments":{"pid":pid}})).ok()?;
            if st["exited"].as_bool() != Some(true) {
                return None;
            }
            out = Some(parse_typeperf(&String::from_utf8_lossy(&unb64(st["out-data"].as_str().unwrap_or("")))));
        }
        _ => {}
    }
    let args = [r"\GPU Engine(*)\Utilization Percentage", "-si", "1", "-sc", "5"];
    let started = agent(uri, vm, json!({"execute":"guest-exec","arguments":{"path":r"C:\Windows\System32\typeperf.exe","arg":args,"capture-output":true}}));
    pending.insert(
        vm.into(),
        started.ok().and_then(|r| r["pid"].as_i64()).ok_or(Instant::now() + Duration::from_secs(30)),
    );
    out.filter(|v| !v.is_empty())
}

/// Samples every VM once a second into `shared`.
pub fn spawn_sampler(shared: Arc<Mutex<Shared>>, repaint: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let mut prev: HashMap<String, (Instant, [u64; 5])> = HashMap::new();
        let mut balloon: HashSet<String> = HashSet::new();
        let mut typeperf: HashMap<String, Result<i64, Instant>> = HashMap::new();
        let mut tick = 0u64;
        loop {
            let t0 = Instant::now();
            let conf = Conf::load();
            let uri = conf.uri();
            let slow = tick % 5 == 0;
            let old = shared.lock().unwrap().vms.clone();
            let take_old = |name: &str| {
                let mut v = old.iter().find(|v| v.name == name).cloned().unwrap_or_default();
                v.name = name.into();
                v
            };

            // WinApps' container (docker/podman), and libvirt domains
            let containers: Vec<(Kind, Option<(String, u32)>)> = [Kind::Docker, Kind::Podman]
                .into_iter()
                .filter(|k| has(k.flavor()))
                .map(|k| (k, container::inspect(k)))
                .filter(|(k, i)| i.is_some() || (conf.flavor() == k.flavor() && container::compose_path().exists()))
                .collect();
            let stats = if has("virsh") { domstats(&uri) } else { Ok(vec![]) };
            let any_running = containers.iter().any(|(_, i)| i.as_ref().is_some_and(|(s, _)| s == "running"))
                || stats.as_ref().is_ok_and(|s| s.iter().any(|(_, m)| m.get("state.state").is_some_and(|s| s == "1")));
            let gpu = if any_running { gpu_sample() } else { None };
            let autostart = if has("virsh") { virsh(&uri, &["list", "--all", "--autostart", "--name"]).unwrap_or_default() } else { String::new() };

            let mut sampled: Vec<(Vm, Option<Raw>)> = Vec::new();
            for (name, m) in stats.as_ref().map(Vec::as_slice).unwrap_or_default() {
                let mut vm = take_old(name);
                let raw = sample_libvirt(&uri, &mut vm, m, slow, &autostart, &mut balloon);
                sampled.push((vm, raw));
            }
            for (kind, info) in &containers {
                let mut vm = take_old(&container::label(kind.flavor()));
                let raw = container::sample(*kind, info.as_ref(), &mut vm, slow);
                sampled.push((vm, raw));
            }

            let mut vms = Vec::new();
            for (mut vm, raw) in sampled {
                match raw {
                    None => {
                        prev.remove(&vm.name);
                        vm.fs.clear();
                        vm.ip.clear();
                        vm.gpu_info = None;
                        vm.gpu_guest = false;
                        typeperf.remove(&vm.name);
                    }
                    Some((now, root)) => {
                        if vm.kind == Kind::Libvirt {
                            if let Some(vals) = guest_gpu(&uri, &vm.name, &mut typeperf) {
                                vals.into_iter().for_each(|v| vm.gpu.push(v));
                                vm.gpu_guest = true;
                            }
                        }
                        let t = Instant::now();
                        if let Some((pt, p)) = prev.get(&vm.name) {
                            let dt = t.duration_since(*pt).as_secs_f64().max(0.001);
                            let rate = |i: usize| (now[i].saturating_sub(p[i]) as f64 / dt) as f32;
                            vm.cpu.push((rate(0) / 1e9 / vm.vcpus.max(1) as f32 * 100.0).min(100.0));
                            vm.disk_rd.push(rate(1));
                            vm.disk_wr.push(rate(2));
                            vm.net_rx.push(rate(3));
                            vm.net_tx.push(rate(4));
                        }
                        prev.insert(vm.name.clone(), (t, now));
                        // (the QEMU process can be a bit larger than the VM's memory)
                        vm.mem.push((vm.mem_used as f32 / vm.mem_total.max(1) as f32 * 100.0).min(100.0));
                        if let Some((g, per)) = &gpu {
                            let mut g = g.clone();
                            if !per.is_empty() && root != 0 {
                                let pids = descendants(root);
                                let (u, f) = per.iter().filter(|(p, _)| pids.contains(p)).fold((0.0, 0.0), |a, (_, v)| (a.0 + v.0, a.1 + v.1));
                                g.vm_util = Some(u);
                                g.vm_vram_mb = f;
                            }
                            if !vm.gpu_guest {
                                vm.gpu.push(g.vm_util.unwrap_or(g.host_util));
                            }
                            vm.gpu_info = Some(g);
                        }
                    }
                }
                vms.push(vm);
            }
            {
                let mut s = shared.lock().unwrap();
                s.error = stats.err();
                s.vms = vms;
                s.host_usb = host_usb();
            }
            repaint();
            tick += 1;
            std::thread::sleep(Duration::from_secs(1).saturating_sub(t0.elapsed()));
        }
    });
}

// ---------------------------------------------------------------- WinApps apps

#[derive(Clone)]
pub struct App {
    pub id: String,
    pub name: String,
    pub exe: String,
    pub icon: Option<PathBuf>,
}

pub fn winapps_bin() -> PathBuf {
    let p = home().join(".local/bin/winapps");
    if p.exists() { p } else { "winapps".into() }
}

pub fn winapps_setup_bin() -> String {
    let p = home().join(".local/bin/winapps-setup");
    if p.exists() { sq(p) } else { "winapps-setup".into() }
}

pub fn list_apps() -> Vec<App> {
    let mut apps = Vec::new();
    for base in [home().join(".local/share/winapps/apps"), "/usr/local/share/winapps/apps".into()] {
        for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
            let info: HashMap<String, String> =
                std::fs::read_to_string(e.path().join("info")).unwrap_or_default().lines().filter_map(parse_line).collect();
            let id = e.file_name().to_string_lossy().to_string();
            let icon = ["icon.svg", "icon.png"].iter().map(|f| e.path().join(f)).find(|p| p.exists());
            let name = info.get("FULL_NAME").or(info.get("NAME")).cloned().unwrap_or_else(|| id.clone());
            apps.push(App { id, name, exe: info.get("WIN_EXECUTABLE").cloned().unwrap_or_default(), icon });
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

// ---------------------------------------------------------------- RDP app windows

/// WinApps' open RDP app windows (FreeRDP RemoteApp processes): (pid, the app's name).
pub fn rdp_apps() -> Vec<(u32, String)> {
    let mut apps = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
        if !comm.contains("freerdp") {
            continue;
        }
        let cmd = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
        let args: Vec<String> = cmd.split(|&b| b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        if let Some(app) = args.iter().find_map(|a| a.strip_prefix("/app:")) {
            let name = app.split(',').find_map(|f| f.strip_prefix("name:")).or_else(|| app.split(',').next().and_then(|p| p.rsplit('\\').next()));
            apps.push((pid, name.unwrap_or("an app").trim_start_matches("program:").to_string()));
        }
    }
    apps
}

/// Ends the RDP app windows and their Windows session (the apps exit: Windows client editions allow one remote
/// session, so the desktop can't open next to them without Windows asking). Signing out needs the guest agent
/// (libvirt); without it the session is only disconnected, its apps left running there.
pub fn end_rdp_apps(uri: &str, vm: Option<&str>, user: &str) -> Result<String, String> {
    let apps = rdp_apps();
    for (pid, _) in &apps {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    for _ in 0..50 {
        if rdp_apps().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let Some(vm) = vm else { return Ok("app windows closed".into()) };
    // the user's sessions other than the console (Looking Glass') one: just disconnected, so nobody's in them
    let ps = format!(
        "quser 2>$null | Select-Object -Skip 1 | % {{ $f = -split ($_ -replace '^>', ''); if ($f[0] -eq '{}' -and $f[1] -ne 'console') {{ $id = if ($f[1] -match '^\\d+$') {{ $f[1] }} else {{ $f[2] }}; logoff $id; \"signed out session $id\" }} }}",
        user.rsplit('\\').next().unwrap_or(user).replace('\'', "''")
    );
    let args = ["-NoProfile".to_string(), "-NonInteractive".into(), "-Command".into(), ps];
    let (_, out) = guest_output(uri, vm, "powershell.exe", &args, Duration::from_secs(30))?;
    Ok(if out.trim().is_empty() { "app windows closed".into() } else { format!("apps closed ({})", out.trim().lines().count()) })
}

// ---------------------------------------------------------------- programs installed in Windows

/// Scans for apps in the signed-in user's session (one-off task, no window), so per-user and Store apps count; as
/// SYSTEM, WinApps' ExtractPrograms.ps1 sees only a quarter of them. Prints its output, or NOT-SIGNED-IN.
const SCAN_PS: &str = r#"
$d = 'C:\ProgramData\WinApps'; $out = "$d\detected.txt"
$user = Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" | Invoke-CimMethod -MethodName GetOwner |
  ? User | % { if ($_.Domain) { "$($_.Domain)\$($_.User)" } else { $_.User } } | Select-Object -First 1
if (-not $user) { 'NOT-SIGNED-IN'; exit }
Remove-Item $out, "$out.done" -EA 0
$cmd = "powershell -NoProfile -ExecutionPolicy Bypass -File $d\ExtractPrograms.ps1 > $out & echo.> $out.done"
schtasks /create /tn WinAppsScan /tr "conhost.exe --headless cmd.exe /c $cmd" /sc once /st 00:00 /it /ru $user /f | Out-Null
schtasks /run /tn WinAppsScan | Out-Null
for ($i = 0; $i -lt 240 -and -not (Test-Path "$out.done"); $i++) { Start-Sleep -Milliseconds 250 }
schtasks /delete /tn WinAppsScan /f | Out-Null
if (Test-Path "$out.done") { Get-Content $out -Raw } else { 'NOT-SIGNED-IN' }
Remove-Item $out, "$out.done" -EA 0
"#;

fn scan_cache(vm: &str) -> PathBuf {
    home().join(".cache/winapps-gui/apps").join(vm)
}

/// The programs installed in Windows of the libvirt VM `vm` (running, with the guest agent), saved for next time.
pub fn scan_apps(uri: &str, vm: &str) -> Result<Vec<App>, String> {
    let script = [home().join(".local/bin/winapps-src/install/ExtractPrograms.ps1"), home().join(".local/share/winapps/ExtractPrograms.ps1")]
        .into_iter()
        .find(|p| p.exists())
        .ok_or("WinApps' ExtractPrograms.ps1 wasn't found (~/.local/bin/winapps-src/install)")?;
    let ps = |c: &str| vec!["-NoProfile".to_string(), "-NonInteractive".into(), "-Command".into(), c.into()];
    guest_output(uri, vm, "powershell.exe", &ps(r"New-Item -ItemType Directory -Force C:\ProgramData\WinApps | Out-Null"), Duration::from_secs(30))?;
    copy_to_guest(uri, vm, &script, r"C:\ProgramData\WinApps\ExtractPrograms.ps1", |_| {})?;
    let (_, out) = guest_output(uri, vm, "powershell.exe", &ps(SCAN_PS), Duration::from_secs(90))?;
    if out.contains("NOT-SIGNED-IN") {
        return Err("nobody is signed in to Windows: sign in (or open an app), then refresh".into());
    }
    let dir = scan_cache(vm);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("detected"), &out).map_err(|e| e.to_string())?;
    Ok(parse_detected(&out, &dir))
}

/// What the last scan of `vm` found; for WinApps' own VM, else what winapps-setup found.
pub fn cached_apps(vm: &str, winapps_vm: bool) -> Option<Vec<App>> {
    let dir = scan_cache(vm);
    if let Ok(t) = std::fs::read_to_string(dir.join("detected")) {
        return Some(parse_detected(&t, &dir));
    }
    let t = std::fs::read_to_string(home().join(".local/share/winapps/detected")).ok().filter(|_| winapps_vm)?;
    let _ = std::fs::create_dir_all(&dir);
    Some(parse_detected(&t, &dir))
}

/// ExtractPrograms.ps1's output (bash arrays NAMES, EXES, ICONS of base64 PNGs); the icons go to `dir`.
fn parse_detected(t: &str, dir: &Path) -> Vec<App> {
    let item = |l: &str, k: &str| l.strip_prefix(k)?.strip_prefix("+=(\"")?.strip_suffix("\")").map(str::to_string);
    let pick = |k: &str| t.lines().filter_map(|l| item(l.trim_end(), k)).collect::<Vec<_>>();
    let (names, exes, icons) = (pick("NAMES"), pick("EXES"), pick("ICONS"));
    let mut apps: Vec<App> = names
        .into_iter()
        .zip(exes)
        .enumerate()
        .map(|(i, (name, exe))| {
            let icon = icons.get(i).filter(|b| !b.is_empty()).and_then(|b| {
                // named by content: egui caches images by path, a rescan must not reuse a name for another icon
                let mut h = std::collections::hash_map::DefaultHasher::new();
                std::hash::Hash::hash(b, &mut h);
                let p = dir.join(format!("{:016x}.png", std::hash::Hasher::finish(&h)));
                (p.exists() || std::fs::write(&p, unb64(b)).is_ok()).then_some(p)
            });
            App { id: String::new(), name, exe, icon }
        })
        .collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Needs a running libvirt VM named in WINAPPS_TEST_VM: cargo test -- --ignored
    #[test]
    #[ignore]
    fn live_scan() {
        let vm = std::env::var("WINAPPS_TEST_VM").unwrap();
        let apps = scan_apps("qemu:///system", &vm).unwrap();
        assert!(apps.len() > 10, "{} apps", apps.len());
        assert!(apps.iter().filter(|a| a.icon.is_some()).count() > apps.len() / 2);
        assert!(cached_apps(&vm, false).is_some_and(|c| c.len() == apps.len()));
    }

    #[test]
    fn parsing() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        for t in [&b""[..], b"f", b"fo", b"foo", b"foobar!"] {
            assert_eq!(unb64(&b64(t)), t);
        }
        let csv = "\r\n\"(PDH-CSV 4.0)\",\"\\\\W\\GPU Engine(pid_1_luid_0x0_0x8D66_phys_0_eng_0_engtype_3D)\\Utilization Percentage\",\
                   \"\\\\W\\GPU Engine(pid_2_luid_0x0_0x8D66_phys_0_eng_0_engtype_3D)\\Utilization Percentage\",\
                   \"\\\\W\\GPU Engine(pid_2_luid_0x0_0x8D66_phys_0_eng_1_engtype_Copy)\\Utilization Percentage\"\r\n\
                   \"12/01/2026 01:18:13.648\",\"20.5\",\"30.0\",\"40.0\"\r\n\"12/01/2026 01:18:14.648\",\" \",\"1.0\",\"0.0\"\r\n";
        assert_eq!(parse_typeperf(csv), vec![50.5, 1.0]);
        assert_eq!(parse_line(r#"export LIBVIRT_DEFAULT_URI="qemu:///system""#), Some(("LIBVIRT_DEFAULT_URI".into(), "qemu:///system".into())));
        assert_eq!(parse_line(r#"# WAVIEWER="looking-glass""#), None);
        assert_eq!(parse_line(r#"LG_PER_APP=1  # comment"#), Some(("LG_PER_APP".into(), "1".into())));
        assert!(!safe_value("a\"b") && !safe_value("$x") && safe_value("P@ss w0rd!"));

        let xml = "<hostdev mode='subsystem' type='usb' managed='yes'><source startupPolicy='optional'><vendor id='0x046d'/>\
                   <product id='0xc52b'/><address bus='3' device='7'/></source><address type='usb' bus='0' port='1'/></hostdev>\
                   <hostdev mode='subsystem' type='pci'></hostdev>";
        let a = usb_in_xml(xml);
        assert_eq!(a, vec![Attached { vid: 0x046d, pid: 0xc52b, addr: Some((3, 7)), qid: None }]);
        let host = vec![
            HostUsb { vid: 0x046d, pid: 0xc52b, bus: 3, dev: 7, port: "3-1".into(), name: "A".into(), key: "046d:c52b@3-1".into() },
            HostUsb { vid: 0x046d, pid: 0xc52b, bus: 3, dev: 9, port: "3-2".into(), name: "B".into(), key: "046d:c52b@3-2".into() },
        ];
        assert!(a[0].matches("046d:c52b@3-1", 0x046d, 0xc52b, &host));
        assert!(!a[0].matches("046d:c52b@3-2", 0x046d, 0xc52b, &host));
        assert_eq!(a[0].key(&host), "046d:c52b@3-1");
        assert_eq!(usb_in_xml(&a[0].xml()), a);

        assert_eq!(parse_ip(" vnet0  52:54:00:aa:bb:cc  ipv4  192.168.122.50/24\n").as_deref(), Some("192.168.122.50"));
        let snaps = parse_snapshots(" Name   Creation Time   State\n----------\n pre-x   2026-11-30 08:29:05 +0100   shutoff\n");
        assert_eq!((snaps[0].name.as_str(), snaps[0].time.as_str(), snaps[0].state.as_str()), ("pre-x", "2026-11-30 08:29:05 +0100", "shutoff"));
        let fs = "<filesystem type='mount' accessmode='passthrough'><driver type='virtiofs'/><source dir='/home/a'/><target dir='home'/></filesystem>";
        assert_eq!(shares_in_xml(fs), vec![("/home/a".to_string(), "home".to_string())]);
        assert_eq!(shares_in_xml(&share_xml("/home/a", "home")), shares_in_xml(fs));

        let dir = std::env::temp_dir().join(format!("winapps-gui-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let det = "NAMES=()\r\nEXES=()\nNAMES+=(\"B app\")\r\nEXES+=(\"C:\\b.exe\")\nICONS+=(\"\")\n\
                   NAMES+=(\"a app\")\nEXES+=(\"C:\\a.exe\")\nICONS+=(\"Zm9v\")\n";
        let apps = parse_detected(det, &dir);
        assert_eq!(apps.iter().map(|a| (a.name.as_str(), a.exe.as_str())).collect::<Vec<_>>(), [("a app", r"C:\a.exe"), ("B app", r"C:\b.exe")]);
        assert_eq!(std::fs::read(apps[0].icon.as_ref().unwrap()).unwrap(), b"foo");
        assert!(apps[1].icon.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// xfreerdp with winapps-shareframe's patches (build-freerdp.sh): RemoteApp windows resize from a band
/// along their edges.
pub fn patched_xfreerdp() -> PathBuf {
    let app = installed().join("bin/xfreerdp");
    if app.exists() { app } else { home().join(".local/opt/freerdp-shareframe/bin/xfreerdp") }
}

/// Where the AppImage's AppRun copies its add-on files (Looking Glass client, xfreerdp, scripts, the vGPU release):
/// WinApps runs them through FREERDP_COMMAND, so they need a path that stays put while the AppImage's mount changes.
pub fn installed() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map_or_else(|| home().join(".local/share"), PathBuf::from).join("winapps-wrapper")
}

/// WinApps itself always comes from upstream: its setup.sh puts it in ~/.local/bin, Nix puts it on PATH.
pub fn winapps_installed() -> bool {
    home().join(".local/bin/winapps").exists() || has("winapps")
}

/// The WinApps this GUI ships (a git checkout of one upstream commit, see packaging/appimage/build.sh) and that commit.
pub fn bundled_winapps() -> Option<(PathBuf, String)> {
    let d = installed().join("winapps");
    let rev = std::fs::read_to_string(d.join(".git/winapps-upstream")).ok()?.trim().to_string();
    d.join("setup.sh").exists().then_some((d, rev))
}

/// Where the installed WinApps runs from (setup.sh --user links ~/.local/bin/winapps to winapps-src/bin/winapps).
pub fn winapps_source() -> Option<PathBuf> {
    let bin = std::fs::canonicalize(home().join(".local/bin/winapps")).ok()?;
    Some(bin.parent()?.parent()?.to_path_buf())
}

/// WinApps' install for this distro, per its README: the dependencies from the package manager, then its setup.sh
/// (Nix: the flake, then its winapps-setup). With `bundled` the setup.sh of the WinApps this GUI ships, offline, and
/// FreeRDP is this GUI's (FREERDP_COMMAND) instead of the distro's; else WinApps' latest from GitHub. None when the
/// distro isn't one the README covers.
pub fn winapps_install_cmd(bundled: bool) -> Option<String> {
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let ship = bundled_winapps().map(|(d, _)| d).filter(|_| bundled);
    let xf = Some(patched_xfreerdp()).filter(|p| p.exists() && ship.is_some());
    install_cmd_for(&os, ship.as_deref(), xf.as_deref())
}

/// WinApps' own uninstall, for the way it was installed: Nix profile, setup.sh --system, or setup.sh --user (also the
/// fallback). It removes the launchers, app shortcuts and app data; winapps.conf and the source folder stay.
pub fn winapps_uninstall_cmd() -> String {
    let bin = std::fs::canonicalize(home().join(".local/bin/winapps"))
        .or_else(|_| run("sh", &["-c", "command -v winapps"]).map(|p| PathBuf::from(p.trim())).and_then(|p| std::fs::canonicalize(p).map_err(|e| e.to_string())))
        .unwrap_or_default();
    let local = home().join(".local/bin/winapps-setup");
    if bin.starts_with("/nix/store") {
        "nix profile remove winapps".into()
    } else if local.exists() {
        format!("{} --user --uninstall", sq(local))
    } else if Path::new("/usr/local/bin/winapps-setup").exists() {
        "/usr/local/bin/winapps-setup --system --uninstall".into()
    } else {
        "bash <(curl -fsSL https://raw.githubusercontent.com/winapps-org/winapps/main/setup.sh) --user --uninstall".into()
    }
}

fn install_cmd_for(os_release: &str, bundled: Option<&Path>, xfreerdp: Option<&Path>) -> Option<String> {
    const SETUP: &str = "bash <(curl -fsSL https://raw.githubusercontent.com/winapps-org/winapps/main/setup.sh) --user";
    use crate::host::Family;
    let (pm, tools, freerdp) = match crate::host::family(os_release)? {
        Family::Nix => return Some("nix profile install github:winapps-org/winapps#winapps && winapps-setup --user".into()),
        Family::Debian => ("sudo apt install -y", "curl dialog git iproute2 libnotify-bin netcat-openbsd", "freerdp3-x11"),
        Family::Fedora => ("sudo dnf install -y", "curl dialog git iproute libnotify nmap-ncat", "freerdp"),
        Family::Arch => ("sudo pacman -Syu --needed", "curl dialog git iproute2 libnotify openbsd-netcat", "freerdp"),
        Family::Suse => ("sudo zypper install -y", "curl dialog git iproute2 libnotify-tools netcat-openbsd", "freerdp"),
        Family::Gentoo => (
            "sudo emerge --ask=n",
            "net-misc/curl dev-util/dialog dev-vcs/git sys-apps/iproute2 x11-libs/libnotify net-analyzer/openbsd-netcat",
            "net-misc/freerdp:3",
        ),
    };
    let Some(src) = bundled else {
        return Some(format!("{pm} {tools} {freerdp} && {SETUP}"));
    };
    // the bundled WinApps: linked where setup.sh --user expects its source (its "git pull" there changes nothing)
    let link = "~/.local/bin/winapps-src";
    let mut cmd = format!("{pm} {tools}{} && mkdir -p ~/.local/bin && {{ [ -e {link} ] || ln -s {} {link}; }}",
        if xfreerdp.is_some() { String::new() } else { format!(" {freerdp}") }, sq(src));
    if let Some(xf) = xfreerdp {
        // WinApps finds FreeRDP through FREERDP_COMMAND: this GUI's, when winapps.conf doesn't name one
        cmd += &format!(
            " && {{ c=~/.config/winapps/winapps.conf; [ ! -f \"$c\" ] || grep -Eq '^\\s*(export\\s+)?FREERDP_COMMAND=' \"$c\" || echo 'FREERDP_COMMAND=\"{}\"' >> \"$c\"; }}",
            xf.display()
        );
    }
    Some(cmd + &format!(" && {link}/setup.sh --user"))
}

#[test]
fn winapps_install_per_distro() {
    let cmd = |s: &str| install_cmd_for(s, None, None).unwrap_or_default();
    assert!(cmd("ID=cachyos\nID_LIKE=arch\n").starts_with("sudo pacman"));
    assert!(cmd("ID=ubuntu\nID_LIKE=debian\n").starts_with("sudo apt"));
    assert!(cmd("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n").starts_with("sudo zypper"));
    assert!(cmd("ID=nixos\n").starts_with("nix profile"));
    assert!(cmd("ID=fedora\n").ends_with("setup.sh) --user"));
    assert_eq!(install_cmd_for("ID=haiku\n", None, None), None);
    assert!(cmd("ID=cachyos\nID_LIKE=arch\n").contains(" freerdp "));
    // the bundled WinApps with this GUI's FreeRDP: no distro FreeRDP, no download
    let b = install_cmd_for("ID=ubuntu\nID_LIKE=debian\n", Some(Path::new("/d/winapps")), Some(Path::new("/d/bin/xfreerdp"))).unwrap();
    assert!(!b.contains("freerdp3-x11") && !b.contains("curl -") && b.contains("ln -s '/d/winapps'") && b.ends_with("winapps-src/setup.sh --user"));
    assert!(b.contains("FREERDP_COMMAND=\"/d/bin/xfreerdp\""));
    let sh = std::process::Command::new("bash").args(["-n", "-c", &b]).status().unwrap();
    assert!(sh.success(), "{b}");
}

/// The ShareFrame vGPU driver release: (gpu-host-setup.sh, the newest *-setup.exe). Looked for in
/// ~/.local/share/winapps-wrapper/vgpu (the AppImage's copy, or a release ZIP unpacked there), then in the driver's
/// development tree.
pub fn vgpu_package() -> (Option<PathBuf>, Option<PathBuf>) {
    let vgpu = installed().join("vgpu");
    let mut places = vec![(vgpu.join("Host setup/gpu-host-setup.sh"), vgpu)];
    let dev = home().join("Coding/vGPU_Driver");
    places.push((dev.join("host/gpu-host-setup.sh"), dev.join("tools/standalone-installer/dist")));
    for (script, dir) in places {
        let setup = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with("-setup.exe"))
            // by date: the build stamp in the name does not rise from build to build
            .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
        if script.exists() || setup.is_some() {
            return (script.exists().then_some(script), setup);
        }
    }
    (None, None)
}

// ---------------------------------------------------------------- bundled Windows and host parts, and their updates

/// The Looking Glass Windows driver's files: the indirect display driver, its helper, the mouse filter, the installer.
pub const LG_IDD_FILES: [&str; 8] =
    ["LGIdd.dll", "LGIdd.inf", "lgidd.cat", "LGInput.dll", "LGInput.inf", "LGInput.cat", "LGIddHelper.exe", "LGIddInstall.exe"];

/// The Looking Glass Windows driver: the AppImage's copy, else the driver build tree's newest build (by date).
/// Returns its folder and version (LGIdd.inf's DriverVer).
pub fn lg_idd_package() -> Option<(PathBuf, String)> {
    let dev = std::fs::read_dir(home().join("shareframe-gpu-spike/lg-build"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("results-patched"))
        .map(|e| e.path().join("build"))
        .filter(|d| LG_IDD_FILES.iter().all(|f| d.join(f).exists()))
        .max_by_key(|d| d.join("LGIdd.dll").metadata().and_then(|m| m.modified()).ok());
    let d = [installed().join("lg-idd")].into_iter().chain(dev).find(|d| LG_IDD_FILES.iter().all(|f| d.join(f).exists()))?;
    let v = inf_version(&std::fs::read(d.join("LGIdd.inf")).ok()?)?;
    Some((d, v))
}

/// An INF's DriverVer version ("DriverVer = 12/03/2026,14.3.35.563"); INFs are UTF-16 or 8-bit.
fn inf_version(b: &[u8]) -> Option<String> {
    let text = match b {
        [0xff, 0xfe, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(b).into_owned(),
    };
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        k.trim().eq_ignore_ascii_case("DriverVer").then(|| v.split(',').nth(1).map(|x| x.trim().to_string()))?
    })
}

/// The version in a ShareFrame setup's name: shareframe-virtual-display-driver-100.6.101.58728-setup.exe -> 100.6.101.58728.
pub fn setup_version(p: &Path) -> Option<String> {
    let n = p.file_name()?.to_string_lossy().into_owned();
    Some(n.strip_prefix("shareframe-virtual-display-driver-")?.strip_suffix("-setup.exe")?.to_string())
}

/// winapps-shareframe's script that starts apps in Windows (Looking Glass mode), as the GUI ships it.
pub fn launch_app_script() -> Option<PathBuf> {
    Some(Conf::load().lg_script()?.parent()?.join("guest/launch-app.ps1")).filter(|p| p.exists())
}
const LAUNCH_APP_IN_WINDOWS: &str = r"C:\ProgramData\WinApps\launch-app.ps1";

pub fn sha256(p: &Path) -> Option<String> {
    let out = run("sha256sum", &[&p.to_string_lossy()]).ok()?;
    Some(out.split_whitespace().next()?.to_uppercase())
}

/// The host's GPU setup (gpu-host-setup.sh, ShareFrame's virglrenderer) was last run from this vGPU release.
pub fn host_setup_stamp() -> PathBuf {
    installed().join("host-setup.version")
}

/// What Windows has installed of the parts the GUI ships.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WinParts {
    /// the virtio GPU's driver version (ShareFrame's, or another driver's)
    pub vgpu: Option<String>,
    pub vgpu_name: String,
    /// the Looking Glass indirect display driver's version, and whether its device runs
    pub lg_idd: Option<String>,
    pub lg_idd_ok: bool,
    /// SHA-256 of launch-app.ps1 in Windows (None: Looking Glass mode isn't provisioned)
    pub launch_app: Option<String>,
}

pub fn win_parts(uri: &str, vm: &str) -> Result<WinParts, String> {
    let script = format!(
        r"$d = Get-CimInstance Win32_PnPSignedDriver
$g = $d | Where-Object {{ $_.HardWareID -match 'VEN_1AF4&DEV_1050' }} | Select-Object -First 1
'vgpu=' + $g.DriverVersion
'vgpuname=' + $g.DeviceName
'lgidd=' + ($d | Where-Object {{ $_.HardWareID -eq 'Root\LGIdd' }} | Select-Object -First 1).DriverVersion
'lgiddok=' + [bool](Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {{ $_.HardwareID -contains 'Root\LGIdd' -and $_.Status -eq 'OK' }})
'launch=' + (Get-FileHash '{LAUNCH_APP_IN_WINDOWS}' -ErrorAction SilentlyContinue).Hash
"
    );
    let out = guest_ps(uri, vm, &script, Duration::from_secs(90))?;
    let get = |k: &str| out.lines().find_map(|l| l.trim().strip_prefix(k).map(str::to_string)).filter(|v| !v.is_empty());
    if get("lgiddok=").is_none() {
        return Err(format!("unexpected output: {}", out.trim()));
    }
    Ok(WinParts {
        vgpu: get("vgpu="),
        vgpu_name: get("vgpuname=").unwrap_or_default(),
        lg_idd: get("lgidd="),
        lg_idd_ok: get("lgiddok=").as_deref() == Some("True"),
        launch_app: get("launch="),
    })
}

/// Installs (or replaces) the ShareFrame vGPU driver: copies the setup in and runs it silently.
pub fn install_vgpu(uri: &str, vm: &str, setup: &Path, gpumem: &str, progress: &dyn Fn(&str, f32)) -> Result<String, String> {
    let dst = r"C:\Windows\Temp\shareframe-setup.exe";
    copy_to_guest(uri, vm, setup, dst, |f| progress("Copying the vGPU driver setup into Windows", f * 0.8))?;
    progress("Running the vGPU driver setup silently (a few minutes)", 0.85);
    let mut args = vec!["/S".to_string()];
    if !gpumem.is_empty() {
        args.push(format!("/GPUMEM={gpumem}"));
    }
    match guest_run(uri, vm, dst, &args, Duration::from_secs(1200))? {
        0 => Ok(format!("vGPU driver {} installed", setup_version(setup).unwrap_or_default())),
        c => Err(format!("the vGPU driver setup exited with code {c}")),
    }
}

/// Installs (or replaces) the Looking Glass Windows driver. Test-signed: Windows must have test signing on (the
/// ShareFrame setup turns it on); when it's off this turns it on and asks for a restart first.
pub fn install_lg_idd(uri: &str, vm: &str, dir: &Path, progress: &dyn Fn(&str, f32)) -> Result<String, String> {
    const D: &str = r"C:\ProgramData\shareframe-idd";
    progress("Checking Windows' test signing", 0.02);
    // (the old driver's helper keeps the files open: uninstall it before copying)
    let out = guest_ps(
        uri,
        vm,
        &format!(
            r"if (-not ((bcdedit /enum '{{current}}') -match 'testsigning\s+Yes')) {{ bcdedit /set testsigning on | Out-Null; 'testsigning=off'; exit }}
$e = '{D}\LGIddInstall.exe'; if (Test-Path $e) {{ & $e uninstall 2>&1 | Out-Null }}
New-Item -ItemType Directory -Force '{D}' | Out-Null; 'ready'"
        ),
        Duration::from_secs(180),
    )?;
    if out.contains("testsigning=off") {
        return Err("Windows' test signing was off (it loads test-signed drivers only with it on). It's on now: restart \
                    Windows, then install again. (Secure Boot must be off for it.)"
            .into());
    }
    if !out.contains("ready") {
        return Err(format!("unexpected output: {}", out.trim()));
    }
    for (i, f) in LG_IDD_FILES.iter().enumerate() {
        copy_to_guest(uri, vm, &dir.join(f), &format!(r"{D}\{f}"), |x| {
            progress("Copying the Looking Glass driver into Windows", 0.1 + 0.6 * (i as f32 + x) / LG_IDD_FILES.len() as f32)
        })?;
    }
    progress("Installing the Looking Glass driver", 0.75);
    let script = format!(
        r"foreach ($c in 'lgidd.cat', 'LGInput.cat') {{
  $s = (Get-AuthenticodeSignature '{D}\' + $c).SignerCertificate
  if ($s -and -not (Get-ChildItem Cert:\LocalMachine\TrustedPublisher | Where-Object Thumbprint -eq $s.Thumbprint)) {{
    $p = Join-Path $env:TEMP 'lgidd-signer.cer'; Export-Certificate -Cert $s -FilePath $p | Out-Null
    foreach ($st in 'Root', 'TrustedPublisher') {{ certutil -addstore -f $st $p | Out-Null }}
  }}
}}
$k = 'HKLM:\SOFTWARE\LookingGlass\IDD'
if (-not (Test-Path $k)) {{ New-Item $k -Force | Out-Null }}
if ($null -eq (Get-ItemProperty $k -Name Monitors -ErrorAction SilentlyContinue)) {{ Set-ItemProperty $k -Name Monitors -Value 1 -Type DWord }}
$c = 1
foreach ($try in 1, 2) {{
  ((& '{D}\LGIddInstall.exe' install 2>&1 | Out-String -Width 200) -replace [char]0, '').Trim()
  $c = $LASTEXITCODE; if ($c -eq 0) {{ break }}; Start-Sleep 10
}}
Start-Sleep 5
'exit=' + $c
'running=' + [bool](Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {{ $_.HardwareID -contains 'Root\LGIdd' -and $_.Status -eq 'OK' }})"
    );
    let out = guest_ps(uri, vm, &script, Duration::from_secs(300))?;
    let tail = || out.trim().lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" / ");
    if !out.contains("exit=0") {
        return Err(format!("the installer failed: {}", tail()));
    }
    if !out.contains("running=True") {
        return Err(format!("installed, but the device doesn't run (Device Manager says why): {}", tail()));
    }
    Ok(format!("Looking Glass driver {} installed", lg_idd_package().map(|p| p.1).unwrap_or_default()))
}

/// Puts the GUI's launch-app.ps1 into Windows (the Looking Glass launch tasks run it from there).
pub fn update_launch_app(uri: &str, vm: &str, src: &Path) -> Result<String, String> {
    copy_to_guest(uri, vm, src, LAUNCH_APP_IN_WINDOWS, |_| {})?;
    Ok("launch script updated".into())
}

#[test]
fn inf_version_reads_utf16_and_8bit() {
    let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("[Version]\r\nDriverVer = 12/03/2026,14.3.35.563\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(inf_version(&utf16).as_deref(), Some("14.3.35.563"));
    assert_eq!(inf_version(b"DriverVer=01/01/2026,1.2.3.4").as_deref(), Some("1.2.3.4"));
    assert_eq!(setup_version(Path::new("/x/shareframe-virtual-display-driver-100.6.101.58728-setup.exe")).as_deref(), Some("100.6.101.58728"));
}

/// What this GUI ships (the AppImage's copies, or the development trees), found once per run.
pub struct Bundled {
    pub vgpu_setup: Option<PathBuf>,
    pub vgpu_ver: Option<String>,
    pub host_script: Option<PathBuf>,
    pub lg_idd: Option<(PathBuf, String)>,
    /// launch-app.ps1 and its SHA-256
    pub launch_app: Option<(PathBuf, String)>,
}

pub fn bundled() -> &'static Bundled {
    static B: std::sync::OnceLock<Bundled> = std::sync::OnceLock::new();
    B.get_or_init(|| {
        let (host_script, vgpu_setup) = vgpu_package();
        Bundled {
            vgpu_ver: vgpu_setup.as_deref().and_then(setup_version),
            vgpu_setup,
            host_script,
            lg_idd: lg_idd_package(),
            launch_app: launch_app_script().and_then(|p| Some((p.clone(), sha256(&p)?))),
        }
    })
}

/// What a reset keeps: without these WinApps can't reach Windows at all.
pub const KEEP_ON_RESET: [&str; 9] =
    ["RDP_USER", "RDP_PASS", "RDP_DOMAIN", "RDP_IP", "WAFLAVOR", "VM_NAME", "LIBVIRT_DEFAULT_URI", "DOCKER_HOST", "CONTAINER_HOST"];

/// Resets winapps.conf to WinApps' defaults: keeps only KEEP_ON_RESET (WinApps fills in the rest itself), after
/// saving the old file next to it. Returns the backup.
pub fn conf_reset() -> Result<PathBuf, String> {
    let path = conf_path();
    let stamp = run("date", &["+%Y%m%d-%H%M%S"])?;
    let backup = path.with_file_name(format!("winapps.conf.{}.bak", stamp.trim()));
    // (copies the mode too: the file holds the password)
    std::fs::copy(&path, &backup).map_err(|e| format!("backup {}: {e}", backup.display()))?;
    let conf = Conf::load();
    let mut out = format!(
        "# winapps.conf, reset to WinApps' defaults by the WinApps Wrapper. The previous file: {}\n\
         # Settings not listed here use WinApps' built-in defaults.\n",
        backup.display()
    );
    for k in KEEP_ON_RESET {
        if let Some(v) = conf.get(k) {
            let export = if EXPORTED.contains(&k) { "export " } else { "" };
            out += &format!("{export}{k}=\"{v}\"\n");
        }
    }
    // RDP through this GUI's FreeRDP (as the viewer switch sets it): a WinApps installed from the AppImage has no other
    let xf = patched_xfreerdp();
    if xf.exists() {
        out += &format!("FREERDP_COMMAND=\"{}\"\n", xf.display());
    }
    std::fs::write(&path, out).map_err(|e| e.to_string())?;
    Ok(backup)
}

#[test]
#[ignore] // sets HOME: run alone (cargo test conf_reset_keeps_connection -- --ignored)
fn conf_reset_keeps_connection() {
    let dir = std::env::temp_dir().join(format!("winapps-reset-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(".config/winapps")).unwrap();
    unsafe { std::env::set_var("HOME", &dir) };
    std::fs::write(conf_path(), "RDP_USER=\"me\"\nRDP_PASS=\"p w\"\nexport LIBVIRT_DEFAULT_URI=\"qemu:///system\"\nWAFLAVOR=\"libvirt\"\nRDP_FLAGS=\"/x\"\nFREERDP_COMMAND=\"/lg\"\n").unwrap();
    let backup = conf_reset().unwrap();
    let new = std::fs::read_to_string(conf_path()).unwrap();
    println!("{new}");
    assert!(new.contains("RDP_USER=\"me\"") && new.contains("RDP_PASS=\"p w\"") && new.contains("export LIBVIRT_DEFAULT_URI=") && new.contains("WAFLAVOR=\"libvirt\""));
    assert!(!new.contains("RDP_FLAGS") && !new.contains("FREERDP_COMMAND"));
    assert!(std::fs::read_to_string(backup).unwrap().contains("RDP_FLAGS"));
    let _ = std::fs::remove_dir_all(&dir);
}
