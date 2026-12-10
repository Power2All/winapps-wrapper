//! WinApps' Docker / Podman VM: the `WinApps` container from ~/.config/winapps/compose.yaml (dockur/windows).
use crate::backend::*;
use std::path::{Path, PathBuf};

/// Container name WinApps uses (bin/winapps CONTAINER_NAME).
pub const NAME: &str = "WinApps";

pub fn label(engine: &str) -> String {
    format!("WinApps ({engine})")
}

pub fn compose_path() -> PathBuf {
    home().join(".config/winapps/compose.yaml")
}

fn compose_prefix(kind: Kind) -> Vec<String> {
    let p = compose_path().display().to_string();
    match kind {
        Kind::Podman => vec!["podman-compose".into(), "--file".into(), p],
        _ => vec!["docker".into(), "compose".into(), "--file".into(), p],
    }
}

pub fn compose(kind: Kind, args: &[&str]) -> Result<String, String> {
    let pre = compose_prefix(kind);
    let all: Vec<&str> = pre[1..].iter().map(String::as_str).chain(args.iter().copied()).collect();
    run(&pre[0], &all)
}

/// The compose command line for a terminal.
pub fn compose_shell(kind: Kind) -> String {
    let pre = compose_prefix(kind);
    format!("{} {}", pre[..pre.len() - 1].join(" "), sq(&pre[pre.len() - 1]))
}

/// (status, pid) of the WinApps container, None when it doesn't exist.
pub fn inspect(kind: Kind) -> Option<(String, u32)> {
    let out = run(kind.flavor(), &["inspect", "--format", "{{.State.Status}} {{.State.Pid}}", NAME]).ok()?;
    let (s, p) = out.trim().split_once(' ')?;
    Some((s.into(), p.parse().unwrap_or(0)))
}

fn state_code(status: &str) -> i64 {
    match status {
        "running" => 1,
        "paused" => 3,
        "restarting" | "removing" => 4,
        _ => 5, // created, exited, dead, unknown
    }
}

pub fn power(kind: Kind, action: &str) -> Result<String, String> {
    let e = kind.flavor();
    match action {
        // `up -d` creates the container if needed and applies compose.yaml changes (RAM, CPU, disk size)
        "start" if compose_path().exists() => compose(kind, &["up", "-d"]),
        "start" => run(e, &["start", NAME]),
        // dockur shuts Windows down cleanly on SIGTERM; WinApps' compose allows it 120 s
        "shutdown" => run(e, &["stop", "-t", "120", NAME]),
        "destroy" => run(e, &["kill", NAME]),
        "reboot" => run(e, &["restart", "-t", "120", NAME]),
        "suspend" => run(e, &["pause", NAME]),
        "resume" => run(e, &["unpause", NAME]),
        _ => Err(format!("unknown action {action}")),
    }
}

/// QEMU's command line inside the container whose init process is `pid`.
fn qemu_args(pid: u32) -> Option<Vec<String>> {
    descendants(pid).into_iter().map(cmdline).find(|a| a.first().is_some_and(|c| c.contains("qemu-system")))
}

/// nc arguments for the container's QEMU human monitor (dockur: unix socket or telnet, depending on version).
fn monitor_args(args: &[String]) -> Option<Vec<String>> {
    args.windows(2)
        .filter(|w| w[0] == "-monitor")
        .filter_map(|w| {
            let spec = w[1].split(',').next()?;
            if let Some(path) = spec.strip_prefix("unix:") {
                Some(vec!["-U".into(), path.into()])
            } else {
                let (host, port) = spec.strip_prefix("telnet:").or(spec.strip_prefix("tcp:"))?.rsplit_once(':')?;
                Some(vec![if host.is_empty() { "127.0.0.1".into() } else { host.into() }, port.into()])
            }
        })
        .next_back()
}

/// One QEMU monitor command, run with nc inside the container.
pub fn monitor(kind: Kind, cmd: &str) -> Result<String, String> {
    let (status, pid) = inspect(kind).ok_or("the container doesn't exist")?;
    if status != "running" {
        return Err("the container isn't running".into());
    }
    let args = qemu_args(pid).ok_or("QEMU isn't running yet")?;
    let mon = monitor_args(&args).ok_or("QEMU has no monitor")?;
    let script = r#"c=$1; shift; (printf '%s\n' "$c"; sleep 0.4) | nc -q0 "$@""#;
    let mut a = vec!["exec", NAME, "sh", "-c", script, "_", cmd];
    a.extend(mon.iter().map(String::as_str));
    let out = run(kind.flavor(), &a)?;
    match out.lines().find(|l| l.trim_start().starts_with("Error")) {
        Some(e) => Err(e.trim().into()),
        None => Ok(out),
    }
}

/// QEMU device id for a USB device identity.
pub fn qemu_id(key: &str) -> String {
    // FNV-1a: stable across runs, unlike std's hasher
    let h = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("wa{h:016x}")
}

pub fn usb_attach(kind: Kind, key: &str, h: &HostUsb) -> Result<String, String> {
    // hostbus + hostport: exactly this device, in this port
    let port = h.port.split_once('-').map_or(h.port.as_str(), |(_, p)| p);
    monitor(kind, &format!("device_add usb-host,id={},hostbus={},hostport={port}", qemu_id(key), h.bus))
}

pub fn usb_detach(kind: Kind, key: &str) -> Result<String, String> {
    monitor(kind, &format!("device_del {}", qemu_id(key)))
}

fn info_usb_ids(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split("ID: ").nth(1))
        .map(|id| id.split([',', ' ', '\r']).next().unwrap_or("").to_string())
        .filter(|id| id.starts_with("wa"))
        .collect()
}

/// `KEY: "value"` from compose.yaml (WinApps' compose keeps one per line under `environment:`).
pub fn compose_get(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(compose_path()).ok()?;
    text.lines().find_map(|l| {
        let v = l.trim().strip_prefix(key)?.strip_prefix(':')?.trim();
        Some(match v.strip_prefix('"') {
            Some(r) => r.split('"').next().unwrap_or("").into(),
            None => v.split(" #").next().unwrap_or("").trim().into(),
        })
    })
}

pub fn compose_set(key: &str, val: &str) -> Result<(), String> {
    if !safe_value(val) {
        return Err(format!("{key}: \" \\ $ ` can't be used"));
    }
    let text = std::fs::read_to_string(compose_path()).map_err(|e| e.to_string())?;
    let mut found = false;
    let out: Vec<String> = text
        .lines()
        .map(|l| {
            let t = l.trim_start();
            if t.strip_prefix(key).is_some_and(|r| r.starts_with(':')) {
                found = true;
                format!("{}{key}: \"{val}\"", &l[..l.len() - t.len()])
            } else {
                l.into()
            }
        })
        .collect();
    if !found {
        return Err(format!("{key} isn't in compose.yaml"));
    }
    std::fs::write(compose_path(), out.join("\n") + "\n").map_err(|e| e.to_string())
}

pub struct NewVm<'a> {
    pub kind: Kind,
    pub version: &'a str,
    pub ram_gb: u32,
    pub cores: u32,
    pub disk_gb: u32,
    pub user: &'a str,
    pub pass: &'a str,
}

/// WinApps' compose.yaml with the user's choices, plus /dev/bus/usb so USB devices can be passed through.
pub fn compose_yaml(n: &NewVm) -> String {
    let oem = home().join(".local/bin/winapps-src/oem");
    let oem = if oem.exists() { oem.display().to_string() } else { "./oem".into() };
    let podman = if n.kind == Kind::Podman { "    group_add:\n      - keep-groups\n" } else { "" };
    format!(
        r#"# Written by winapps-gui from WinApps' compose.yaml. Options: https://github.com/dockur/windows
name: "winapps"
volumes:
  data:
services:
  windows:
    image: ghcr.io/dockur/windows:latest
    container_name: WinApps
    environment:
      VERSION: "{version}"
      RAM_SIZE: "{ram}G"
      CPU_CORES: "{cores}"
      DISK_SIZE: "{disk}G"
      USERNAME: "{user}"
      PASSWORD: "{pass}"
      HOME: "${{HOME}}"
    ports:
      - "127.0.0.1:8006:8006"
      - "127.0.0.1:3389:3389/tcp"
      - "127.0.0.1:3389:3389/udp"
    cap_add:
      - NET_ADMIN
      - NET_RAW
    stop_grace_period: 120s
    restart: on-failure
    volumes:
      - data:/storage
      - ${{HOME}}:/shared
      - {oem}:/oem
    devices:
      - /dev/kvm
      - /dev/net/tun
      - /dev/bus/usb
{podman}"#,
        version = n.version,
        ram = n.ram_gb,
        cores = n.cores,
        disk = n.disk_gb,
        user = n.user,
        pass = n.pass,
    )
}

/// Fills a Vm from the container; returns the counters when it runs.
pub fn sample(kind: Kind, info: Option<&(String, u32)>, vm: &mut Vm, slow: bool) -> Option<Raw> {
    vm.kind = kind;
    vm.usb_config.clear();
    vm.snapshots.clear();
    vm.shares = vec![(home().display().to_string(), r"\\host.lan\Data".into())];
    let Some((status, pid)) = info else {
        vm.state = 0;
        return None;
    };
    vm.state = state_code(status);
    if slow || vm.disks.is_empty() {
        let script = r#"for f in /storage/data.*; do [ -f "$f" ] && stat -c '%n %s %b %B' "$f"; done"#;
        vm.disks = run(kind.flavor(), &["exec", NAME, "sh", "-c", script])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                let n = |i: usize| w.get(i)?.parse::<u64>().ok();
                Some(Disk {
                    dev: Path::new(w.first()?).file_name()?.to_string_lossy().into(),
                    path: format!("volume winapps_data:{}", w[0]),
                    capacity: n(1)?,
                    allocation: n(2)? * n(3)?,
                })
            })
            .collect();
    }
    if vm.state != 1 {
        if vm.state == 5 {
            vm.usb_live.clear();
        }
        return None;
    }

    let args = qemu_args(*pid).unwrap_or_default();
    let arg = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
    vm.vcpus = arg("-smp").and_then(|s| s.split(',').next()?.parse().ok()).unwrap_or(0);
    vm.mem_total = arg("-m").and_then(|s| {
        let s = s.split(',').next()?.to_uppercase();
        let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
        Some(n.parse::<u64>().ok()? << match unit { "G" => 30, "K" => 10, _ => 20 })
    }).unwrap_or(0);
    vm.mem_max = vm.mem_total;
    vm.gl = args.iter().any(|a| a.contains("gl=on") || a.contains("-gl"));

    // the container's cgroup: CPU time, memory, disk I/O; its network namespace: traffic
    let cg = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let cg = Path::new("/sys/fs/cgroup").join(cg.lines().find_map(|l| l.strip_prefix("0::"))?.trim_start_matches('/'));
    let rd = |f: &str| std::fs::read_to_string(cg.join(f)).unwrap_or_default();
    let cpu_us: u64 = rd("cpu.stat").lines().find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok())?;
    let io = |k: &str| -> u64 {
        rd("io.stat").split_whitespace().filter_map(|kv| kv.strip_prefix(k)?.parse::<u64>().ok()).sum()
    };
    vm.mem_used = rd("memory.current").trim().parse().unwrap_or(0);
    vm.mem_note = " (container)";
    let net = std::fs::read_to_string(format!("/proc/{pid}/net/dev")).unwrap_or_default();
    let ifs: Vec<(String, u64, u64)> = net
        .lines()
        .filter_map(|l| {
            let (n, r) = l.split_once(':')?;
            let w: Vec<u64> = r.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            Some((n.trim().into(), *w.first()?, *w.get(8)?))
        })
        .collect();
    let eth = ifs.iter().find(|i| i.0 == "eth0");
    let (rx, tx) = match eth {
        Some(e) => (e.1, e.2),
        None => ifs.iter().filter(|i| i.0 != "lo").fold((0, 0), |a, i| (a.0 + i.1, a.1 + i.2)),
    };

    if slow {
        vm.usb_live = monitor(kind, "info usb")
            .map(|o| info_usb_ids(&o).into_iter().map(|q| Attached { qid: Some(q), ..Default::default() }).collect())
            .unwrap_or_default();
    }
    Some(([cpu_us * 1000, io("rbytes="), io("wbytes="), rx, tx], *pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsing() {
        let a: Vec<String> = ["qemu-system-x86_64", "-monitor", "unix:/run/shm/monitor.sock,server=on,wait=off", "-m", "8G"].map(String::from).to_vec();
        assert_eq!(monitor_args(&a), Some(vec!["-U".to_string(), "/run/shm/monitor.sock".to_string()]));
        let t: Vec<String> = ["-monitor", "telnet:localhost:7100,server,nowait"].map(String::from).to_vec();
        assert_eq!(monitor_args(&t), Some(vec!["localhost".to_string(), "7100".to_string()]));
        let q = qemu_id("046d:c52b:ABC");
        assert!(q.starts_with("wa") && q.len() == 18 && q == qemu_id("046d:c52b:ABC"));
        let out = format!("(qemu) info usb\r\n  Device 0.1, Port 1, Speed 480 Mb/s, Product QEMU USB Tablet\r\n  Device 0.2, Port 2, Speed 12 Mb/s, Product USB Receiver, ID: {q}\r\n");
        assert_eq!(info_usb_ids(&out), vec![q]);
        let y = compose_yaml(&NewVm { kind: Kind::Docker, version: "11", ram_gb: 8, cores: 4, disk_gb: 64, user: "me", pass: "pw" });
        assert!(y.contains("RAM_SIZE: \"8G\"") && y.contains("${HOME}:/shared") && y.contains("/dev/bus/usb"));
    }
}
