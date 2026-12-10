mod backend;
mod container;
mod host;
mod libvirt;
mod vm;

// The AppImage build links with --wrap=hypot,hypotf (packaging/appimage/inside.sh): glibc 2.35 gave hypot a new symbol
// version, the only thing that kept the GUI off glibc 2.34 (RHEL 9). UI geometry doesn't need hypot's overflow care.
#[unsafe(no_mangle)]
extern "C" fn __wrap_hypot(x: f64, y: f64) -> f64 {
    (x * x + y * y).sqrt()
}
#[unsafe(no_mangle)]
extern "C" fn __wrap_hypotf(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

use backend::*;
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Frame, Margin, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const BG: Color32 = Color32::from_rgb(13, 17, 27);
pub const SIDE: Color32 = Color32::from_rgb(18, 23, 36);
pub const CARD: Color32 = Color32::from_rgb(24, 31, 48);
pub const LINE: Color32 = Color32::from_rgb(40, 50, 74);
pub const DIM: Color32 = Color32::from_rgb(130, 142, 170);
pub const ACCENT: Color32 = Color32::from_rgb(92, 141, 255);
pub const GREEN: Color32 = Color32::from_rgb(60, 205, 140);
pub const AMBER: Color32 = Color32::from_rgb(245, 180, 70);
pub const RED: Color32 = Color32::from_rgb(240, 90, 100);
pub const PURPLE: Color32 = Color32::from_rgb(175, 120, 255);
pub const CYAN: Color32 = Color32::from_rgb(70, 200, 230);
pub const PINK: Color32 = Color32::from_rgb(240, 110, 180);

#[derive(Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum Tab {
    #[default]
    Apps,
    Settings,
    NewVm,
    Vm(String),
}

/// A USB device the user added to a VM's list.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedUsb {
    pub key: String,
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    /// containers only: hook it when the VM starts (libvirt keeps this in the VM's own config)
    #[serde(default)]
    pub auto: bool,
}

/// winapps.conf keys that belong to one VM; kept per VM when WinApps is switched to another one.
pub const PER_VM: [&str; 5] = ["RDP_USER", "RDP_PASS", "RDP_DOMAIN", "RDP_IP", "WAVIEWER"];

/// What survives a restart.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Saved {
    pub tab: Tab,
    pub usb: HashMap<String, Vec<SavedUsb>>,
    pub driver_setup: String,
    pub gpumem: String,
    /// per VM: its PER_VM winapps.conf values from when it was last WinApps' VM
    pub creds: HashMap<String, Vec<(String, Option<String>)>>,
}

pub type Job = Box<dyn FnOnce() -> Result<String, String> + Send>;

pub enum Confirm {
    /// New settings for a running VM: apply them and restart now, or apply only (restart later)
    /// (`what` names it in the result toast; `conf`: winapps.conf values set when accepted, either way)
    Restart { vm: String, what: &'static str, text: String, conf: Vec<(&'static str, Option<&'static str>)>, apply: Job, restart: Job },
    ForceOff(String, Kind),
    /// Open the desktop over RDP while these app windows are open: they close and their session signs out
    Desktop(Vec<String>),
    Resetup,
    /// winapps.conf back to WinApps' defaults (keeping the connection to Windows)
    ResetConf,
    Reinstall(Kind),
    Revert(String, String),
    DeleteSnap(String, String),
    /// WinApps isn't installed: run its official installer (the command), or point to its guide (None)
    InstallWinApps(Option<String>),
    /// remove WinApps with its own uninstaller (the command)
    UninstallWinApps(String),
    /// install and set up what an engine needs (the engine, the command)
    InstallEngine(&'static str, String),
}

pub struct Wizard {
    kind: Kind,
    version: String,
    ram_gb: u32,
    cores: u32,
    disk_gb: u32,
    user: String,
    pass: String,
    use_for_wa: bool,
    /// the engine was picked by hand (else it follows what's installed)
    picked: bool,
    /// libvirt: the Windows version and its product key ("" = none), the new VM's name, the Windows ISO (a pool
    /// volume, or "" for the local file), the pool's ISOs
    win: libvirt::Win,
    key: String,
    vm_name: String,
    iso_vol: String,
    iso_file: String,
    pool_isos: Option<Vec<String>>,
}

type Toasts = Arc<Mutex<Vec<(Instant, String, bool)>>>;

pub struct Gui {
    pub saved: Saved,
    pub shared: Arc<Mutex<Shared>>,
    pub conf: Conf,
    pub host_usb: Vec<HostUsb>,
    apps: Vec<App>,
    /// the Apps page's VM (empty: WinApps' own)
    apps_vm: String,
    /// per VM: the programs in its Windows, and whether a scan is running
    found: Arc<Mutex<HashMap<String, (bool, Result<Vec<App>, String>)>>>,
    filter: String,
    manual: String,
    toasts: Toasts,
    /// The running driver install: (step, 0..1)
    pub busy: Arc<Mutex<Option<(String, f32)>>>,
    pub usb_pick: Option<String>,
    pub confirm: Option<Confirm>,
    /// resources being edited
    pub edit: Option<vm::Edit>,
    /// per VM: the vGPU memory setting read from Windows (Err: reading, or why it can't be read)
    pub vram: Arc<Mutex<HashMap<String, Result<GpuMem, String>>>>,
    /// per VM: what Windows has installed of the parts this GUI ships (Err: reading, or why it can't be read)
    pub parts: Arc<Mutex<HashMap<String, Result<WinParts, String>>>>,
    /// per engine: when its host check last started, and its result
    host_checks: Arc<Mutex<HashMap<&'static str, (std::time::Instant, Option<Vec<host::Check>>)>>>,
    pub snap_name: String,
    pub share: (String, String),
    settings: HashMap<String, String>,
    wizard: Wizard,
    prev_state: HashMap<String, i64>,
}

pub fn newest_driver_setup() -> String {
    vgpu_package().1.map(|p| p.display().to_string()).unwrap_or_default()
}

pub fn host_ram_gb() -> u32 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok()))
        .map_or(16, |kib| (kib / 1048576) as u32)
}

pub fn host_cores() -> u32 {
    std::thread::available_parallelism().map_or(4, |n| n.get() as u32)
}

pub fn bytes(b: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"]; // (powers of 1024: IEC units)
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{v:.0} {}", units[i]) } else { format!("{v:.1} {}", units[i]) }
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = Color32::from_rgb(10, 13, 21);
    v.faint_bg_color = SIDE;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.6);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0, LINE);
    for (w, fill) in [
        (&mut v.widgets.noninteractive, CARD),
        (&mut v.widgets.inactive, Color32::from_rgb(36, 45, 68)),
        (&mut v.widgets.hovered, Color32::from_rgb(50, 62, 92)),
        (&mut v.widgets.active, ACCENT.gamma_multiply(0.7)),
        (&mut v.widgets.open, Color32::from_rgb(36, 45, 68)),
    ] {
        w.corner_radius = CornerRadius::same(8);
        if fill != CARD {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
        }
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 28.0;
    });
}

pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(14)
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
}

pub fn heading(ui: &mut Ui, icon: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon).size(18.0).color(ACCENT));
        ui.label(RichText::new(text).size(17.0).strong().color(Color32::WHITE));
    });
    ui.add_space(4.0);
}

/// App tiles; a click on an enabled one sets `open`.
fn app_grid(ui: &mut Ui, apps: &[App], enabled: bool, open: &mut Option<App>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
        for a in apps {
            let (rect, resp) = ui.allocate_exact_size(vec2(132.0, 120.0), if enabled { Sense::click() } else { Sense::hover() });
            let hovered = enabled && resp.hovered();
            let p = ui.painter();
            p.rect(rect, 14, if hovered { Color32::from_rgb(34, 44, 68) } else { CARD }, Stroke::new(1.0, if hovered { ACCENT } else { LINE }), egui::StrokeKind::Inside);
            let icon = egui::Rect::from_center_size(pos2(rect.center().x, rect.top() + 38.0), Vec2::splat(48.0));
            match &a.icon {
                Some(path) => {
                    egui::Image::new(format!("file://{}", path.display())).fit_to_exact_size(icon.size()).paint_at(ui, icon);
                }
                None => {
                    p.circle_filled(icon.center(), 24.0, ACCENT.gamma_multiply(0.3));
                    let ch = a.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                    p.text(icon.center(), Align2::CENTER_CENTER, ch, FontId::proportional(22.0), Color32::WHITE);
                }
            }
            let g = ui.painter().layout(a.name.clone(), FontId::proportional(13.0), if enabled { Color32::WHITE } else { Color32::GRAY }, rect.width() - 14.0);
            ui.painter().galley(pos2(rect.center().x - g.size().x / 2.0, rect.top() + 72.0), g, Color32::WHITE);
            let resp = resp.on_hover_text(&a.exe);
            if enabled && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *open = Some(a.clone());
            }
        }
    });
}

pub fn hint(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).size(12.0).color(DIM));
}

pub fn pill(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(20)
        .inner_margin(Margin::symmetric(10, 3))
        .show(ui, |ui| ui.label(RichText::new(text).size(12.5).strong().color(color)));
}

pub fn page_title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(28.0).strong().color(Color32::WHITE));
}

pub fn state_color(vm: &Vm) -> Color32 {
    match vm.state {
        1 => GREEN,
        3 | 4 | 7 => AMBER,
        6 => RED,
        _ => DIM,
    }
}

/// Full-width sidebar entry; returns true when clicked.
fn nav_item(ui: &mut Ui, selected: bool, dot: Option<Color32>, text: &str, right: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 10, ACCENT.gamma_multiply(0.22));
        p.rect_filled(egui::Rect::from_min_size(rect.min + vec2(0.0, 9.0), vec2(3.0, 20.0)), 2, ACCENT);
    } else if resp.hovered() {
        p.rect_filled(rect, 10, Color32::from_white_alpha(8));
    }
    let mut x = rect.left() + 14.0;
    if let Some(c) = dot {
        p.circle_filled(pos2(x + 4.0, rect.center().y), 4.5, c);
        if c == GREEN {
            p.circle_filled(pos2(x + 4.0, rect.center().y), 8.0, c.gamma_multiply(0.18));
        }
        x += 18.0;
    }
    let tc = if selected { Color32::WHITE } else { Color32::from_rgb(200, 208, 228) };
    p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, text, FontId::proportional(14.5), tc);
    p.text(pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, right, FontId::monospace(12.0), DIM);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

const VERSIONS: [(&str, &str); 12] = [
    ("11", "Windows 11 Pro"),
    ("11l", "Windows 11 LTSC"),
    ("11e", "Windows 11 Enterprise"),
    ("tiny11", "Tiny11"),
    ("10", "Windows 10 Pro"),
    ("10l", "Windows 10 LTSC"),
    ("10e", "Windows 10 Enterprise"),
    ("8e", "Windows 8.1 Enterprise"),
    ("7u", "Windows 7 Ultimate"),
    ("2025", "Windows Server 2025"),
    ("2022", "Windows Server 2022"),
    ("2019", "Windows Server 2019"),
];

enum Field {
    Text(&'static str),
    Password,
    Toggle(&'static str, &'static str),
}

const SETTINGS: [(&str, &str, Field); 18] = [
    ("RDP_USER", "Windows user", Field::Text("")),
    ("RDP_PASS", "Windows password", Field::Password),
    ("RDP_DOMAIN", "Domain", Field::Text("none")),
    ("RDP_IP", "VM address", Field::Text("found automatically")),
    ("RDP_PORT", "RDP port", Field::Text("3389")),
    ("RDP_SCALE", "Scale (%)", Field::Text("100, 140 or 180")),
    ("RDP_FLAGS", "Extra FreeRDP flags", Field::Text("e.g. /cert:tofu /sound /microphone +home-drive")),
    ("FREERDP_COMMAND", "FreeRDP command", Field::Text("found automatically")),
    ("REMOVABLE_MEDIA", "Removable media folder", Field::Text("/run/media")),
    ("AUTOPAUSE", "Pause the VM when no app is open", Field::Toggle("on", "off")),
    ("AUTOPAUSE_TIME", "…after (seconds)", Field::Text("300")),
    ("BOOT_TIMEOUT", "Boot timeout (s)", Field::Text("120")),
    ("PORT_TIMEOUT", "RDP port timeout (s)", Field::Text("5")),
    ("HIDEF", "HiDef (RemoteFX)", Field::Toggle("on", "off")),
    ("DEBUG", "Debug log", Field::Toggle("true", "false")),
    // Connections: empty = the local daemon. Exported, so WinApps' own virsh/docker/podman calls use them too.
    ("LIBVIRT_DEFAULT_URI", "libvirt connection", Field::Text("local: qemu:///system  (remote: qemu+ssh://user@host/system)")),
    ("DOCKER_HOST", "Docker host", Field::Text("local socket  (remote: ssh://user@host)")),
    ("CONTAINER_HOST", "Podman host", Field::Text("local socket  (remote: ssh://user@host/run/podman/podman.sock)")),
];

impl Gui {
    pub fn toast(&self, msg: impl Into<String>, ok: bool) {
        self.toasts.lock().unwrap().push((Instant::now(), msg.into(), ok));
    }

    /// Runs `f` off the UI thread and reports its result as a toast.
    pub fn bg(&self, what: &str, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let (toasts, what) = (self.toasts.clone(), what.to_string());
        std::thread::spawn(move || {
            let r = f();
            let msg = match &r {
                Ok(s) if s.trim().is_empty() => format!("{what}: done"),
                Ok(s) => format!("{what}: {}", s.trim().lines().last().unwrap_or("")),
                Err(e) => format!("{what} failed: {e}"),
            };
            toasts.lock().unwrap().push((Instant::now(), msg, r.is_ok()));
        });
    }

    pub fn virsh_bg(&self, what: &str, args: &[&str]) {
        let uri = self.conf.uri();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        self.bg(what, move || virsh(&uri, &args.iter().map(String::as_str).collect::<Vec<_>>()).map(|_| String::new()));
    }

    /// start / shutdown / destroy / reboot / suspend / resume, for either kind of VM.
    pub fn power(&self, name: &str, kind: Kind, action: &'static str, what: &str) {
        let (uri, name) = (self.conf.uri(), name.to_string());
        self.bg(what, move || {
            if kind.is_container() { container::power(kind, action) } else { virsh(&uri, &[action, &name]) }.map(|_| String::new())
        });
    }

    pub fn terminal(&self, cmd: &str) {
        if let Err(e) = in_terminal(cmd) {
            self.toast(e, false);
        }
    }

    pub fn setup_cmd(&self) -> String {
        format!("{} --user", winapps_setup_bin())
    }

    pub fn set_conf(&mut self, key: &str, val: Option<&str>) {
        match conf_set(key, val) {
            Ok(()) => self.toast(format!("{key} saved to winapps.conf"), true),
            Err(e) => self.toast(format!("Could not write winapps.conf: {e}"), false),
        }
        self.conf = Conf::load();
    }

    /// Points WinApps at another VM: flavor, VM_NAME, and that VM's user/password/address/viewer.
    pub fn use_for_winapps(&mut self, name: &str, kind: Kind) {
        let cur = self.conf.wa_vm();
        if cur != name {
            let vals = PER_VM.iter().map(|k| (k.to_string(), self.conf.get(k).map(String::from))).collect();
            self.saved.creds.insert(cur, vals);
        }
        let restore: Vec<(String, Option<String>)> = match self.saved.creds.get(name) {
            Some(c) => c.clone(),
            None if kind.is_container() => vec![
                ("RDP_USER".into(), container::compose_get("USERNAME")),
                ("RDP_PASS".into(), container::compose_get("PASSWORD")),
                ("RDP_IP".into(), None),
                ("WAVIEWER".into(), None),
            ],
            None => vec![],
        };
        let mut r = conf_set("WAFLAVOR", Some(kind.flavor()));
        if !kind.is_container() {
            r = r.and(conf_set("VM_NAME", Some(name)));
        }
        for (k, v) in restore {
            r = r.and(conf_set(&k, v.as_deref()));
        }
        match r {
            Ok(()) => self.toast(format!("WinApps now uses {name}"), true),
            Err(e) => self.toast(format!("Could not write winapps.conf: {e}"), false),
        }
        self.conf = Conf::load();
        self.settings.clear();
    }

    fn launch(&self, args: &[&str], what: &str) {
        match spawn(winapps_bin(), args) {
            Ok(()) => self.toast(format!("Launching {what}…"), true),
            Err(e) => self.toast(format!("Could not start winapps: {e}"), false),
        }
    }

    // ------------------------------------------------------------ apps page

    /// Scans `vm`'s Windows for programs in the background (libvirt, running, guest agent).
    fn scan(&self, vm: &str) {
        let (store, uri, n) = (self.found.clone(), self.conf.uri(), vm.to_string());
        let mut map = store.lock().unwrap();
        let prev = map.remove(&n).map(|(_, r)| r).unwrap_or(Ok(vec![]));
        map.insert(n.clone(), (true, prev));
        drop(map);
        std::thread::spawn(move || {
            let r = scan_apps(&uri, &n);
            let mut map = store.lock().unwrap();
            let r = match (r, map.remove(&n)) {
                (Err(e), Some((_, Ok(old)))) if !old.is_empty() => {
                    eprintln!("app scan of {n}: {e}");
                    Ok(old)
                }
                (r, _) => r,
            };
            map.insert(n, (false, r));
        });
    }

    fn apps_page(&mut self, ui: &mut Ui, vms: &[Vm]) {
        let wa = self.conf.wa_vm();
        // VMs to pick from: the running ones, and WinApps' own
        let mut choices: Vec<&Vm> = vms.iter().filter(|v| v.running() || v.name == wa).collect();
        choices.sort_by_key(|v| (v.name != wa, v.name.clone()));
        if !choices.iter().any(|v| v.name == self.apps_vm) {
            self.apps_vm = wa.clone();
        }
        let sel = self.apps_vm.clone();
        let vm = vms.iter().find(|v| v.name == sel);
        let is_wa = sel == wa;
        let scannable = vm.is_some_and(|v| v.kind == Kind::Libvirt && v.running());

        // what this VM's Windows has: the last scan at once, and a fresh one per run of the GUI when it runs
        let state = self.found.lock().unwrap().get(&sel).cloned();
        let state = match state {
            Some(s) => s,
            None => match cached_apps(&sel, is_wa) {
                Some(apps) => {
                    self.found.lock().unwrap().insert(sel.clone(), (false, Ok(apps.clone())));
                    if scannable {
                        self.scan(&sel);
                    }
                    (scannable, Ok(apps))
                }
                None if scannable => {
                    self.scan(&sel);
                    (true, Ok(vec![]))
                }
                None => (false, Err("not scanned yet: start the VM, then refresh".into())),
            },
        };

        ui.horizontal(|ui| {
            page_title(ui, "Apps");
            ui.add_space(8.0);
            if choices.len() > 1 {
                egui::ComboBox::from_id_salt("apps_vm").selected_text(&sel).show_ui(ui, |ui| {
                    for v in &choices {
                        let label = format!("{}{} · {}", v.name, if v.name == wa { " (WinApps)" } else { "" }, v.state_text());
                        ui.selectable_value(&mut self.apps_vm, v.name.clone(), label);
                    }
                });
            }
            if is_wa {
                let lg = self.conf.get("WAVIEWER") == Some("looking-glass");
                pill(ui, if lg { "Looking Glass" } else { "RDP" }, PURPLE);
            }
            match vm {
                Some(v) => pill(ui, &format!("{} · {}", v.name, v.state_text()), state_color(v)),
                None => pill(ui, &format!("{sel} not found"), RED),
            }
            if state.0 {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = ui.add_enabled(!state.0, egui::Button::new("⟳ Refresh"));
                if r.on_hover_text("Scans Windows for installed programs again (VM running)").clicked() {
                    self.apps = list_apps();
                    self.conf = Conf::load();
                    if scannable {
                        self.scan(&sel);
                    }
                }
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔍 Search apps").desired_width(220.0));
            });
        });
        if is_wa {
            hint(ui, "Each app opens as its own window. WinApps starts the VM when it is off.");
        } else {
            ui.horizontal(|ui| {
                hint(ui, format!("WinApps uses “{wa}”: to open these apps, switch it to {sel}."));
                if let Some(v) = vm
                    && ui.button("★ Use this VM for WinApps").clicked() {
                        self.use_for_winapps(&v.name, v.kind);
                    }
            });
        }
        ui.add_space(10.0);

        if is_wa {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("🖥  Windows desktop").size(15.0)).min_size(vec2(180.0, 40.0))).clicked() {
                        // Windows client editions allow one remote session: RDP app windows and the desktop can't
                        // both be open (Looking Glass shows the one console session, apps and desktop alike)
                        let open: Vec<String> = rdp_apps().into_iter().map(|(_, n)| n).collect();
                        if self.conf.get("WAVIEWER") != Some("looking-glass") && !open.is_empty() {
                            self.confirm = Some(Confirm::Desktop(open));
                        } else {
                            self.launch(&["windows"], "the Windows desktop");
                        }
                    }
                    ui.separator();
                    ui.label("Run a program:");
                    let r = ui.add(egui::TextEdit::singleline(&mut self.manual).hint_text(r"C:\Path\To\Program.exe").desired_width(320.0));
                    let go = ui.button("▶ Run").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    if go && !self.manual.trim().is_empty() {
                        let m = self.manual.trim().to_string();
                        self.launch(&["manual", &m], &m);
                    }
                });
            });
            ui.add_space(12.0);
        }

        let f = self.filter.to_lowercase();
        let keep = |a: &App| f.is_empty() || a.name.to_lowercase().contains(&f) || a.id.contains(&f) || a.exe.to_lowercase().contains(&f);
        // WinApps' own apps (with their menu entries) first; then the rest of what Windows has
        let added: Vec<App> = if is_wa { self.apps.iter().filter(|a| keep(a)).cloned().collect() } else { vec![] };
        let known = |a: &App| self.apps.iter().any(|w| w.exe.eq_ignore_ascii_case(&a.exe));
        let others: Vec<App> = match &state.1 {
            Ok(list) => list.iter().filter(|a| keep(a) && !(is_wa && known(a))).cloned().collect(),
            Err(_) => vec![],
        };

        let mut open: Option<App> = None;
        if is_wa {
            ui.label(RichText::new("In WinApps (app menu)").strong());
            if added.is_empty() {
                hint(ui, "None yet: use “Add apps” in the VM tab (winapps-setup --add-apps).");
            }
            app_grid(ui, &added, true, &mut open);
            ui.add_space(14.0);
        }
        ui.label(RichText::new(format!("In Windows ({})", others.len())).strong());
        match &state.1 {
            Err(e) => hint(ui, e.as_str()),
            Ok(_) if state.0 && others.is_empty() => hint(ui, "Scanning Windows for installed programs…"),
            Ok(_) if others.is_empty() && f.is_empty() => hint(ui, "Nothing else found."),
            Ok(_) => {}
        }
        if !scannable && vm.is_some_and(|v| v.kind.is_container()) {
            hint(ui, "Containers can't be scanned live: this is what winapps-setup found.");
        }
        app_grid(ui, &others, is_wa, &mut open);

        if let Some(a) = open {
            if !a.id.is_empty() {
                self.launch(&[&a.id], &a.name);
            } else {
                self.launch(&["manual", &a.exe], &a.name);
            }
        }
    }

    // ------------------------------------------------------------ settings page

    fn settings_page(&mut self, ui: &mut Ui) {
        if self.settings.is_empty() {
            self.settings = SETTINGS.iter().map(|(k, _, _)| (k.to_string(), self.conf.get(k).unwrap_or("").to_string())).collect();
        }
        page_title(ui, "WinApps settings");
        hint(ui, format!("{}  ·  WinApps uses {} ({})", conf_path().display(), self.conf.wa_vm(), self.conf.flavor()));
        ui.horizontal(|ui| match winapps_installed() {
            true => {
                pill(ui, "WinApps installed", GREEN);
                let src = winapps_source();
                match (&src, bundled_winapps()) {
                    (Some(s), Some((d, rev))) if s.starts_with(&d) => {
                        ui.label(RichText::new(format!("{rev}, from this app")).color(DIM))
                            .on_hover_text("Installed from the WinApps this app ships: an update of this app updates it too");
                    }
                    (Some(s), _) => {
                        ui.label(RichText::new(s.display().to_string()).color(DIM));
                    }
                    _ => {}
                }
                if ui.small_button("🗑 Uninstall WinApps").on_hover_text("Runs WinApps' own uninstaller in a terminal").clicked() {
                    self.confirm = Some(Confirm::UninstallWinApps(winapps_uninstall_cmd()));
                }
            }
            false => {
                pill(ui, "WinApps not installed", AMBER);
                if let Some((_, rev)) = bundled_winapps() {
                    let r = ui.small_button(format!("⬇ Install WinApps {rev}"));
                    if r.on_hover_text("The WinApps this app ships, tested with it: offline, with this app's FreeRDP").clicked() {
                        self.confirm = Some(Confirm::InstallWinApps(winapps_install_cmd(true)));
                    }
                }
                let r = ui.small_button("⬇ Latest from GitHub");
                if r.on_hover_text("Dependencies from your package manager, then WinApps' official installer (newest)").clicked() {
                    self.confirm = Some(Confirm::InstallWinApps(winapps_install_cmd(false)));
                }
            }
        });
        ui.add_space(10.0);
        card(ui, |ui| {
            egui::Grid::new("settings").num_columns(2).spacing(vec2(16.0, 10.0)).show(ui, |ui| {
                for (key, label, field) in &SETTINGS {
                    let v = self.settings.entry(key.to_string()).or_default();
                    ui.label(*label).on_hover_text(*key);
                    match field {
                        Field::Text(h) => {
                            ui.add(egui::TextEdit::singleline(v).hint_text(*h).desired_width(420.0));
                        }
                        Field::Password => {
                            ui.add(egui::TextEdit::singleline(v).password(true).desired_width(420.0));
                        }
                        Field::Toggle(on, off) => {
                            let mut b = v == on;
                            if ui.checkbox(&mut b, "").changed() {
                                *v = if b { on } else { off }.to_string();
                            }
                        }
                    }
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new("💾 Save").strong()).fill(ACCENT.gamma_multiply(0.7))).clicked() {
                    let mut errs = Vec::new();
                    for (k, _, _) in &SETTINGS {
                        let v = self.settings[*k].trim();
                        if self.conf.get(k).unwrap_or("") != v
                            && let Err(e) = conf_set(k, (!v.is_empty()).then_some(v)) {
                                errs.push(e);
                            }
                    }
                    self.conf = Conf::load();
                    match errs.is_empty() {
                        true => self.toast("Settings saved", true),
                        false => self.toast(errs.join("; "), false),
                    }
                }
                if ui.button("Reload").clicked() {
                    self.conf = Conf::load();
                    self.settings.clear();
                }
                if ui.button("📝 Open winapps.conf").clicked() {
                    let _ = spawn("xdg-open", &[&conf_path().to_string_lossy()]);
                }
                let r = ui.add_enabled(conf_path().exists(), egui::Button::new(RichText::new("↺ Reset to defaults").color(AMBER)));
                if r.on_hover_text("Back to WinApps' defaults, keeping user, password, address and VM; the old file is backed up").clicked() {
                    self.confirm = Some(Confirm::ResetConf);
                }
            });
            hint(ui, "Empty fields are commented out, so WinApps uses its default. Connections left empty use the local daemon.");
            hint(ui, "A remote engine is managed from here, but WinApps reaches its Windows over RDP: set the VM address. Looking Glass only works with a local VM (shared memory).");
        });
    }

    // ------------------------------------------------------------ new VM page

    /// What this computer has of what the engine needs, read in the background (again every 10 s while shown), with
    /// a button that installs and sets up what's missing. True when it's all there.
    fn host_check(&mut self, ui: &mut Ui, kind: Kind) -> bool {
        let key = kind.flavor();
        let result = {
            let mut map = self.host_checks.lock().unwrap();
            let stale = map.get(key).is_none_or(|(t, _)| t.elapsed() > std::time::Duration::from_secs(10));
            if stale {
                let prev = map.get(key).and_then(|e| e.1.clone());
                map.insert(key, (std::time::Instant::now(), prev));
                let (store, uri, ctx) = (self.host_checks.clone(), self.conf.uri(), ui.ctx().clone());
                let remote = match kind {
                    Kind::Docker => self.conf.get("DOCKER_HOST").is_some(),
                    Kind::Podman => self.conf.get("CONTAINER_HOST").is_some(),
                    Kind::Libvirt => false,
                };
                std::thread::spawn(move || {
                    let r = host::checks(kind, &uri, remote);
                    if let Some(e) = store.lock().unwrap().get_mut(key) {
                        e.1 = Some(r);
                    }
                    ctx.request_repaint();
                });
            }
            map.get(key).and_then(|e| e.1.clone())
        };
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(10));
        let Some(checks) = result else {
            hint(ui, "Checking this computer…");
            return false;
        };
        if checks.iter().all(|c| c.state == host::State::Ok) {
            return true;
        }
        ui.label(RichText::new(format!("This computer isn't ready for {key} yet:")).color(AMBER));
        egui::Grid::new("hostcheck").num_columns(3).spacing(vec2(12.0, 4.0)).show(ui, |ui| {
            for c in &checks {
                let (mark, color) = match c.state {
                    host::State::Ok => ("✔", GREEN),
                    host::State::Missing => ("✖", RED),
                    host::State::Relogin => ("↻", AMBER),
                };
                ui.label(RichText::new(mark).color(color));
                ui.label(c.item.label());
                ui.label(RichText::new(c.item.hint(c.state).unwrap_or("")).color(DIM));
                ui.end_row();
            }
        });
        ui.add_space(4.0);
        let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        ui.horizontal(|ui| {
            match host::fix_cmd(&os, &checks) {
                Some(cmd) => {
                    let r = ui.add(egui::Button::new(RichText::new("⬇ Install and set up what's missing").strong()).fill(ACCENT.gamma_multiply(0.7)));
                    if r.on_hover_text(&cmd).clicked() {
                        self.confirm = Some(Confirm::InstallEngine(key, cmd));
                    }
                }
                None if checks.iter().any(|c| c.state == host::State::Missing && c.item.hint(c.state).is_none()) => {
                    hint(ui, "Install the missing parts with your distro's package manager (this app knows the packages of Arch, Debian/Ubuntu, Fedora and openSUSE).");
                }
                None => {}
            }
            if ui.button("⟳ Check again").clicked() {
                self.host_checks.lock().unwrap().remove(key);
            }
        });
        false
    }

    fn new_vm_page(&mut self, ui: &mut Ui, vms: &[Vm]) {
        page_title(ui, "New Windows VM");
        hint(ui, "Every engine runs Windows on QEMU/KVM. Docker and Podman wrap it in dockur/windows, which installs Windows unattended; libvirt runs it directly and gives the most control (Looking Glass, vGPU).");
        ui.add_space(10.0);
        // Until an engine is picked by hand: the first one that's installed
        let installed = |k: Kind| match k {
            Kind::Docker => has("docker"),
            Kind::Podman => has("podman") && has("podman-compose"),
            Kind::Libvirt => has("virsh"),
        };
        if !self.wizard.picked && !installed(self.wizard.kind)
            && let Some(k) = [Kind::Docker, Kind::Podman, Kind::Libvirt].into_iter().find(|k| installed(*k)) {
                self.wizard.kind = k;
            }
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Engine");
                for k in [Kind::Docker, Kind::Podman, Kind::Libvirt] {
                    let r = ui.add(egui::Button::selectable(self.wizard.kind == k, k.flavor()));
                    let r = match k {
                        Kind::Libvirt => r.on_hover_text("QEMU/KVM through libvirt: you create the VM, WinApps uses it"),
                        _ => r.on_hover_text("dockur/windows: downloads and installs Windows unattended"),
                    };
                    if r.clicked() {
                        self.wizard.kind = k;
                        self.wizard.picked = true;
                    }
                }
            });
            ui.add_space(6.0);
            if !self.host_check(ui, self.wizard.kind) {
                return;
            }
            if self.wizard.kind == Kind::Libvirt {
                self.new_libvirt_vm(ui, vms);
                return;
            }
            let w = &mut self.wizard;
            egui::Grid::new("wizard").num_columns(2).spacing(vec2(16.0, 10.0)).show(ui, |ui| {
                ui.label("Windows version");
                let cur = VERSIONS.iter().find(|v| v.0 == w.version).map_or(w.version.clone(), |v| v.1.to_string());
                egui::ComboBox::from_id_salt("ver").selected_text(cur).width(260.0).show_ui(ui, |ui| {
                    for (id, label) in VERSIONS {
                        ui.selectable_value(&mut w.version, id.to_string(), label);
                    }
                });
                ui.end_row();
                ui.label("Memory");
                ui.add(egui::Slider::new(&mut w.ram_gb, 2..=host_ram_gb().max(4)).suffix(" GiB"));
                ui.end_row();
                ui.label("CPU cores");
                ui.add(egui::Slider::new(&mut w.cores, 1..=host_cores()));
                ui.end_row();
                ui.label("Disk");
                ui.add(egui::Slider::new(&mut w.disk_gb, 32..=1024).suffix(" GiB").logarithmic(true));
                ui.end_row();
                ui.label("Windows user");
                ui.add(egui::TextEdit::singleline(&mut w.user).desired_width(260.0));
                ui.end_row();
                ui.label("Password");
                ui.add(egui::TextEdit::singleline(&mut w.pass).password(true).desired_width(260.0));
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut w.use_for_wa, "Make WinApps use this VM");
                ui.end_row();
            });
            let exists = vms.iter().any(|v| v.kind == w.kind && v.state != 0);
            let valid = !w.user.trim().is_empty() && !w.pass.is_empty() && safe_value(&w.user) && safe_value(&w.pass);
            if exists {
                ui.label(RichText::new("A WinApps container already exists for this engine: use “Reinstall Windows” in its tab.").color(AMBER));
            }
            if !valid {
                hint(ui, "User and password are required and can't contain \" \\ $ `");
            }
            if container::compose_path().exists() {
                hint(ui, "The current compose.yaml is kept as compose.yaml.bak-<time>.");
            }
            ui.add_space(6.0);
            let go = ui.add_enabled(!exists && valid, egui::Button::new(RichText::new("✨ Create and install Windows").strong()).fill(ACCENT.gamma_multiply(0.7)));
            if go.clicked() {
                self.create_vm();
            }
            hint(ui, "Installing takes 10–30 minutes; watch it at http://127.0.0.1:8006. Then use “Add apps” in its tab.");
        });
    }

    /// The libvirt part of the New VM page: virt-install with an unattended install (libvirt.rs).
    fn new_libvirt_vm(&mut self, ui: &mut Ui, vms: &[Vm]) {
        let uri = self.conf.uri();
        if self.wizard.pool_isos.is_none() {
            let isos = libvirt::pool_isos(&uri);
            if self.wizard.iso_vol.is_empty() {
                self.wizard.iso_vol = isos.iter().find(|n| n.to_lowercase().contains("win")).or(isos.first()).cloned().unwrap_or_default();
            }
            self.wizard.pool_isos = Some(isos);
        }
        let tools = ["virt-install", "xorriso"].into_iter().filter(|t| !has(t)).collect::<Vec<_>>();
        let virtio = virtio_iso();
        let w = &mut self.wizard;
        egui::Grid::new("wizard-libvirt").num_columns(2).spacing(vec2(16.0, 10.0)).show(ui, |ui| {
            ui.label("Windows version");
            let before = w.win;
            egui::ComboBox::from_id_salt("win").selected_text(w.win.label()).width(260.0).show_ui(ui, |ui| {
                for v in libvirt::Win::ALL {
                    ui.selectable_value(&mut w.win, v, v.label());
                }
            });
            // the generic key follows the version, unless one of your own was typed
            if w.win != before && libvirt::Win::ALL.iter().any(|v| v.pro_key() == w.key.trim()) {
                w.key = w.win.pro_key().into();
            }
            ui.end_row();
            ui.label("Product key");
            ui.add(egui::TextEdit::singleline(&mut w.key).hint_text("none: Setup asks, or takes the ISO's edition").desired_width(320.0))
                .on_hover_text("Prefilled with Microsoft's generic key for Pro: installs Pro without activating it. Your own key activates.");
            ui.end_row();
            ui.label("VM name");
            ui.add(egui::TextEdit::singleline(&mut w.vm_name).desired_width(260.0));
            ui.end_row();
            ui.label("Windows ISO");
            let isos = w.pool_isos.clone().unwrap_or_default();
            let cur = if w.iso_vol.is_empty() { "A local file…".to_string() } else { w.iso_vol.clone() };
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("iso").selected_text(cur).width(260.0).show_ui(ui, |ui| {
                    for v in &isos {
                        ui.selectable_value(&mut w.iso_vol, v.clone(), v);
                    }
                    ui.selectable_value(&mut w.iso_vol, String::new(), "A local file…");
                });
                if ui.small_button("⟳").on_hover_text("Re-read the storage pool").clicked() {
                    w.pool_isos = None;
                }
            });
            ui.end_row();
            if w.iso_vol.is_empty() {
                ui.label("");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut w.iso_file).hint_text("/path/to/Win11.iso").desired_width(320.0));
                    if has("kdialog") && ui.button("Browse…").clicked()
                        && let Ok(p) = run("kdialog", &["--getopenfilename", &home().to_string_lossy(), "*.iso"]) {
                            w.iso_file = p.trim().to_string();
                        }
                });
                ui.end_row();
            }
            ui.label("Memory");
            ui.add(egui::Slider::new(&mut w.ram_gb, 4..=host_ram_gb().max(4)).suffix(" GiB"));
            ui.end_row();
            ui.label("CPU cores");
            ui.add(egui::Slider::new(&mut w.cores, 1..=host_cores()));
            ui.end_row();
            ui.label("Disk");
            ui.add(egui::Slider::new(&mut w.disk_gb, 64..=1024).suffix(" GiB").logarithmic(true));
            ui.end_row();
            ui.label("Windows user");
            ui.add(egui::TextEdit::singleline(&mut w.user).desired_width(260.0));
            ui.end_row();
            ui.label("Password");
            ui.add(egui::TextEdit::singleline(&mut w.pass).password(true).desired_width(260.0));
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut w.use_for_wa, "Make WinApps use this VM");
            ui.end_row();
        });

        let name = w.vm_name.trim().to_string();
        let name_ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        let taken = vms.iter().any(|v| v.name == name);
        let iso_ok = if w.iso_vol.is_empty() { std::path::Path::new(w.iso_file.trim()).is_file() } else { true };
        let creds_ok = !w.user.trim().is_empty() && !w.pass.is_empty() && safe_value(&w.user) && safe_value(&w.pass);
        let busy = self.busy.lock().unwrap().clone();
        let problems: Vec<String> = [
            (!tools.is_empty()).then(|| format!("Install {} first.", tools.join(" and "))),
            virtio.is_none().then(|| "The virtio-win ISO is needed (its drivers): /usr/share/virtio-win or ~/.cache/winapps-shareframe/dl.".into()),
            (!name_ok).then(|| "The VM name may only use letters, digits, - _ .".into()),
            taken.then(|| format!("A VM named {name} already exists.")),
            (!iso_ok).then(|| "Pick a Windows ISO.".into()),
            (!creds_ok).then(|| "User and password are required and can't contain \" \\ $ `".into()),
        ]
        .into_iter()
        .flatten()
        .collect();
        for p in &problems {
            ui.label(RichText::new(p).size(12.0).color(AMBER));
        }
        ui.add_space(6.0);
        if let Some((step, f)) = busy {
            ui.add(egui::ProgressBar::new(f).text(step).animate(true).fill(ACCENT));
            return;
        }
        let go = ui.add_enabled(problems.is_empty(), egui::Button::new(RichText::new("✨ Create and install Windows").strong()).fill(ACCENT.gamma_multiply(0.7)));
        hint(ui, match w.win {
            libvirt::Win::W11 => "virt-install with UEFI, a TPM, a virtio disk and network and the QEMU guest agent",
            libvirt::Win::W10 | libvirt::Win::W81 => "virt-install with UEFI, a virtio disk and network and the QEMU guest agent",
            libvirt::Win::W7 => "virt-install with a BIOS, a SATA disk and an e1000 network card (Windows 7 has drivers for them)",
        });
        hint(ui, "Windows (Pro) installs unattended with WinApps' RDP settings, 20–40 minutes. Then use “Add apps” in its tab; for Looking Glass, “Provision Looking Glass” in its Maintenance card (Windows 10 and 11).");
        if !go.clicked() {
            return;
        }

        let v = libvirt::NewVm {
            uri,
            name: name.clone(),
            win: w.win,
            key: w.key.trim().to_string(),
            iso: if w.iso_vol.is_empty() { libvirt::Iso::File(w.iso_file.trim().into()) } else { libvirt::Iso::Volume(w.iso_vol.clone()) },
            ram_gb: w.ram_gb,
            cores: w.cores,
            disk_gb: w.disk_gb,
            user: w.user.trim().to_string(),
            pass: w.pass.clone(),
        };
        let (use_for_wa, user, pass) = (w.use_for_wa, v.user.clone(), v.pass.clone());
        if use_for_wa {
            self.saved.creds.remove(&name);
            self.use_for_winapps(&name, Kind::Libvirt);
            for (k, val) in [("RDP_USER", Some(user.as_str())), ("RDP_PASS", Some(pass.as_str())), ("RDP_IP", None), ("WAVIEWER", None)] {
                if let Err(e) = conf_set(k, val) {
                    self.toast(format!("Could not write winapps.conf: {e}"), false);
                }
            }
            self.conf = Conf::load();
            self.settings.clear();
        }
        let busy = self.busy.clone();
        *busy.lock().unwrap() = Some(("Starting…".into(), 0.05));
        self.wizard.pool_isos = None;
        self.bg("New VM", move || {
            let steps = ["Preparing", "Copying", "Creating", "Starting"];
            let set = |s: &str| {
                let i = steps.iter().position(|p| s.starts_with(p)).unwrap_or(0);
                *busy.lock().unwrap() = Some((s.to_string(), 0.1 + 0.25 * i as f32));
            };
            let r = libvirt::create(&v, &set);
            *busy.lock().unwrap() = None;
            r
        });
        self.saved.tab = Tab::Vm(name);
    }

    fn create_vm(&mut self) {
        let w = &self.wizard;
        let p = container::compose_path();
        if p.exists() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            if let Err(e) = std::fs::copy(&p, p.with_extension(format!("yaml.bak-{t}"))) {
                return self.toast(format!("Could not back up compose.yaml: {e}"), false);
            }
        }
        let yaml = container::compose_yaml(&container::NewVm {
            kind: w.kind,
            version: &w.version,
            ram_gb: w.ram_gb,
            cores: w.cores,
            disk_gb: w.disk_gb,
            user: w.user.trim(),
            pass: &w.pass,
        });
        if let Err(e) = std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| std::fs::write(&p, yaml)) {
            return self.toast(format!("Could not write compose.yaml: {e}"), false);
        }
        let (kind, name) = (w.kind, container::label(w.kind.flavor()));
        if w.use_for_wa {
            self.saved.creds.remove(&name);
            self.use_for_winapps(&name, kind);
        }
        let c = container::compose_shell(kind);
        self.terminal(&format!(
            "{c} up -d && echo && echo 'Windows is being installed. Progress: http://127.0.0.1:8006' && (xdg-open http://127.0.0.1:8006 >/dev/null 2>&1 &)"
        ));
        self.saved.tab = Tab::Vm(name);
    }

    // ------------------------------------------------------------ overlays

    fn confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.confirm else { return };
        // (icon, colour, title, text, main button)
        let (icon, tone, title, text, action) = match c {
            Confirm::Restart { vm, text, .. } => ("⟳", ACCENT, format!("Restart {vm} to apply?"), text.clone(), "Restart now"),
            Confirm::ForceOff(n, _) => ("⏻", RED, format!("Force off {n}?"), "This cuts the power: unsaved work in Windows is lost.".to_string(), "Force off"),
            Confirm::Desktop(apps) => {
                let mut names = apps.clone();
                names.sort();
                names.dedup();
                (
                    "🖥",
                    AMBER,
                    "Close the apps and open the desktop?".into(),
                    format!(
                        "Windows allows one remote session at a time, and {} {} open in one over RDP. Opening the desktop closes {} and signs Windows out of that session.",
                        names.join(", "),
                        if names.len() == 1 { "is" } else { "are" },
                        if names.len() == 1 { "it" } else { "them" },
                    ),
                    "Close apps, open desktop",
                )
            }
            Confirm::ResetConf => (
                "↺",
                AMBER,
                "Reset winapps.conf to defaults?".into(),
                format!(
                    "Every setting goes back to WinApps' default, except what it needs to reach Windows: {}. \
                     Apps open with RDP again. The current file is saved next to it first (winapps.conf.<date>.bak).",
                    KEEP_ON_RESET.join(", ")
                ),
                "Reset",
            ),
            Confirm::Resetup => ("⟲", AMBER, "Re-run WinApps setup?".into(), format!("Opens a terminal running:\n{}", self.setup_cmd()), "Open terminal"),
            Confirm::Reinstall(k) => (
                "♻",
                RED,
                "Reinstall Windows?".into(),
                format!("Deletes the {} container and its C: drive (volume winapps_data) with everything on it, then installs Windows again from compose.yaml.", k.flavor()),
                "Reinstall",
            ),
            Confirm::Revert(vm, s) => ("↶", AMBER, format!("Revert {vm} to “{s}”?"), "Everything since that snapshot is lost.".into(), "Revert"),
            Confirm::DeleteSnap(vm, s) => ("🗑", RED, format!("Delete snapshot “{s}” of {vm}?"), "It can't be restored afterwards.".into(), "Delete"),
            Confirm::InstallWinApps(cmd) => (
                "⬇",
                ACCENT,
                "Install WinApps?".into(),
                match cmd {
                    Some(c) => format!(
                        "WinApps isn't installed. This opens a terminal that installs it with its own installer:\n{c}\n\nThe installer connects to Windows to find its apps: create or start the VM first (VM tab), then come back here."
                    ),
                    None => "WinApps isn't installed, and your distro isn't one its guide covers (no distro packages WinApps, and it \
                             has no release downloads: it installs from its GitHub page). The guide there explains the manual install.".into(),
                },
                if cmd.is_some() { "Install WinApps" } else { "Open WinApps on GitHub" },
            ),
            Confirm::InstallEngine(engine, cmd) => (
                "⬇",
                ACCENT,
                format!("Set up this computer for {engine}?"),
                format!("This opens a terminal running (it asks for your password for sudo):\n{cmd}"),
                "Open terminal",
            ),
            Confirm::UninstallWinApps(cmd) => (
                "🗑",
                RED,
                "Uninstall WinApps?".into(),
                format!(
                    "This opens a terminal running WinApps' own uninstaller:\n{cmd}\n\nIt removes the winapps command, the app \
                     shortcuts and WinApps' app data. Your winapps.conf, the Windows VM and its files stay, and so do the \
                     dependencies (FreeRDP and others), which other programs may use."
                ),
                "Uninstall",
            ),
        };
        let restart = matches!(c, Confirm::Restart { .. });
        let unsaved = matches!(c, Confirm::Desktop(_));
        let (mut go, mut later, mut close) = (false, false, false);
        let frame = Frame::new()
            .fill(Color32::from_rgb(28, 36, 56))
            .stroke(Stroke::new(1.0, tone.gamma_multiply(0.45)))
            .corner_radius(18)
            .inner_margin(Margin::same(24))
            .shadow(egui::Shadow { offset: [0, 14], blur: 42, spread: 0, color: Color32::from_black_alpha(170) });
        let resp = egui::Modal::new(egui::Id::unique("confirm")).frame(frame).backdrop_color(Color32::from_black_alpha(165)).show(ctx, |ui| {
            ui.set_width(500.0);
            ui.horizontal_top(|ui| {
                // round icon badge
                let (r, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                let p = ui.painter();
                p.circle_filled(r.center(), 24.0, tone.gamma_multiply(0.16));
                p.circle_stroke(r.center(), 24.0, Stroke::new(1.0, tone.gamma_multiply(0.5)));
                p.text(r.center(), Align2::CENTER_CENTER, icon, FontId::proportional(22.0), tone);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(RichText::new(title).size(19.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new(text).size(13.5).color(Color32::from_rgb(170, 180, 205)));
                    if restart {
                        ui.label(RichText::new("⚠ Save your work in Windows first.").size(12.5).color(AMBER));
                    }
                    if unsaved {
                        ui.label(RichText::new("⚠ Unsaved work in those apps is lost: save it first.").size(12.5).color(AMBER));
                    }
                });
            });
            ui.add_space(14.0);
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, LINE);
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let size = vec2(0.0, 36.0);
                go = ui
                    .add(egui::Button::new(RichText::new(format!("{icon}  {action}")).strong().color(Color32::WHITE)).fill(tone.gamma_multiply(0.75)).min_size(vec2(140.0, 36.0)))
                    .clicked();
                if restart {
                    later = ui.add(egui::Button::new("Later").min_size(vec2(90.0, 36.0))).on_hover_text("Save the settings now; they apply at the next restart").clicked();
                }
                close = ui.add(egui::Button::new(RichText::new("Cancel").color(DIM)).frame(false).min_size(size)).clicked();
            });
        });
        close |= resp.should_close();
        if (go || later)
            && let Some(Confirm::Restart { conf, .. }) = &self.confirm {
                for (k, v) in conf.clone() {
                    self.set_conf(k, v);
                }
            }
        if go {
            match self.confirm.take() {
                Some(Confirm::Restart { what, apply, restart, .. }) => self.bg(what, move || {
                    let a = apply()?;
                    Ok(format!("{a}; {}", restart()?))
                }),
                Some(Confirm::ForceOff(n, k)) => self.power(&n, k, "destroy", &format!("Force off {n}")),
                Some(Confirm::Desktop(_)) => {
                    let uri = self.conf.uri();
                    let vm = (self.conf.flavor() == "libvirt").then(|| self.conf.wa_vm());
                    let user = self.conf.get("RDP_USER").unwrap_or_default().to_string();
                    self.bg("Windows desktop", move || {
                        let r = end_rdp_apps(&uri, vm.as_deref(), &user)?;
                        spawn(winapps_bin(), &["windows"])?;
                        Ok(format!("{r}; opening the desktop"))
                    });
                }
                Some(Confirm::Resetup) => self.terminal(&self.setup_cmd()),
                Some(Confirm::ResetConf) => {
                    match conf_reset() {
                        Ok(b) => self.toast(format!("winapps.conf reset; the old one is {}", b.display()), true),
                        Err(e) => self.toast(format!("Reset failed: {e}"), false),
                    }
                    self.conf = Conf::load();
                    self.settings.clear();
                }
                Some(Confirm::Reinstall(k)) => {
                    let c = container::compose_shell(k);
                    self.terminal(&format!("{c} down -v && {c} up -d && (xdg-open http://127.0.0.1:8006 >/dev/null 2>&1 &)"));
                }
                Some(Confirm::Revert(vm, s)) => self.virsh_bg(&format!("Revert to {s}"), &["snapshot-revert", &vm, &s]),
                Some(Confirm::DeleteSnap(vm, s)) => self.virsh_bg(&format!("Delete snapshot {s}"), &["snapshot-delete", &vm, &s]),
                Some(Confirm::InstallWinApps(Some(c))) => self.terminal(&c),
                Some(Confirm::InstallWinApps(None)) => {
                    let _ = spawn("xdg-open", &["https://github.com/winapps-org/winapps#installation"]);
                }
                Some(Confirm::UninstallWinApps(c)) => self.terminal(&c),
                Some(Confirm::InstallEngine(engine, c)) => {
                    self.terminal(&c);
                    self.host_checks.lock().unwrap().remove(engine);
                }
                None => {}
            }
        } else if later {
            if let Some(Confirm::Restart { what, apply, .. }) = self.confirm.take() {
                self.bg(what, move || apply().map(|a| format!("{a}; applies at the next restart")));
            }
        } else if close {
            self.confirm = None;
        }
    }

    fn toasts_ui(&self, ctx: &egui::Context) {
        let mut t = self.toasts.lock().unwrap();
        t.retain(|(at, _, ok)| at.elapsed() < Duration::from_secs(if *ok { 6 } else { 15 }));
        if t.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts")).anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -18.0)).show(ctx, |ui| {
            for (_, msg, ok) in t.iter() {
                Frame::new()
                    .fill(Color32::from_rgb(30, 38, 58))
                    .stroke(Stroke::new(1.0, if *ok { GREEN } else { RED }))
                    .corner_radius(10)
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.label(RichText::new(format!("{} {msg}", if *ok { "✔" } else { "✖" })).color(Color32::WHITE));
                    });
            }
        });
    }

    /// Containers have no persistent USB config: hook their "auto" devices when they start.
    fn auto_usb(&mut self, vms: &[Vm]) {
        for vm in vms.iter().filter(|v| v.kind.is_container()) {
            let was = self.prev_state.insert(vm.name.clone(), vm.state);
            if !vm.running() || was.is_none_or(|w| w == 1) {
                continue;
            }
            for s in self.saved.usb.get(&vm.name).into_iter().flatten().filter(|s| s.auto) {
                let Some(h) = self.host_usb.iter().find(|h| h.key == s.key).cloned() else { continue };
                let (kind, key) = (vm.kind, s.key.clone());
                self.bg(&format!("Auto-connect {}", s.name), move || {
                    // QEMU and its monitor come up a little after the container
                    let mut r = Err(String::new());
                    for _ in 0..30 {
                        r = container::usb_attach(kind, &key, &h);
                        if r.is_ok() {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(2));
                    }
                    r
                });
            }
        }
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(500));
        let (vms, err) = {
            let s = self.shared.lock().unwrap();
            self.host_usb = s.host_usb.clone();
            (s.vms.clone(), s.error.clone())
        };
        self.auto_usb(&vms);
        let wa = self.conf.wa_vm();

        egui::Panel::left("nav")
            .exact_size(250.0)
            .resizable(false)
            .frame(Frame::new().fill(SIDE).inner_margin(Margin::same(14)))
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("⊞").size(30.0).color(ACCENT));
                    ui.vertical(|ui| {
                        ui.label(RichText::new("WinApps").size(20.0).strong().color(Color32::WHITE));
                        ui.label(RichText::new(concat!("control center · v", env!("CARGO_PKG_VERSION"))).size(12.0).color(DIM));
                    });
                });
                ui.add_space(18.0);
                ui.label(RichText::new("LIBRARY").size(11.0).color(DIM).strong());
                if nav_item(ui, self.saved.tab == Tab::Apps, None, "▦   Apps", &self.apps.len().to_string()) {
                    self.saved.tab = Tab::Apps;
                }
                if nav_item(ui, self.saved.tab == Tab::Settings, None, "⚙   Settings", "") {
                    self.saved.tab = Tab::Settings;
                    self.settings.clear();
                }
                ui.add_space(14.0);
                ui.label(RichText::new("VIRTUAL MACHINES").size(11.0).color(DIM).strong());
                for vm in &vms {
                    let sel = self.saved.tab == Tab::Vm(vm.name.clone());
                    let right = if vm.running() { format!("{:.0}%", vm.cpu.last()) } else { String::new() };
                    let label = if vm.name == wa { format!("{} ★", vm.name) } else { vm.name.clone() };
                    if nav_item(ui, sel, Some(state_color(vm)), &label, &right) {
                        self.saved.tab = Tab::Vm(vm.name.clone());
                    }
                }
                if nav_item(ui, self.saved.tab == Tab::NewVm, None, "＋  New Windows VM", "") {
                    self.saved.tab = Tab::NewVm;
                }
                if let Some(e) = &err {
                    ui.label(RichText::new(e).color(RED).size(12.0));
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    // bottom-up: the first line added is the lowest. Tight rows: the global spacing is for buttons.
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.spacing_mut().interact_size.y = 14.0;
                    let credit = |ui: &mut Ui, what: (&str, Option<&str>), owner: (&str, &str)| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(RichText::new("©").size(11.0).color(DIM));
                            match what {
                                (t, Some(url)) => ui.hyperlink_to(RichText::new(t).size(11.0).color(ACCENT), url),
                                (t, None) => ui.label(RichText::new(t).size(11.0).color(DIM)),
                            };
                            ui.label(RichText::new("is owned by").size(11.0).color(DIM));
                            ui.hyperlink_to(RichText::new(owner.0).size(11.0).color(ACCENT), owner.1);
                        });
                    };
                    credit(ui, ("WinApps Wrapper", None), ("Power2All", "https://www.power2all.com"));
                    credit(ui, ("WinApps", Some("https://github.com/Fmstrat/winapps/")), ("Fmstrat", "https://github.com/Fmstrat"));
                    credit(ui, ("FreeRDP", Some("https://github.com/FreeRDP/FreeRDP")), ("the FreeRDP team", "https://www.freerdp.com"));
                    credit(ui, ("Looking Glass", Some("https://github.com/gnif/LookingGlass")), ("its authors", "https://looking-glass.io"));
                    // bottom-up: Podman, Docker, then libvirt on top
                    for (flavor, label, conn) in [
                        ("podman", "podman ", self.conf.get("CONTAINER_HOST").unwrap_or("local")),
                        ("docker", "docker ", self.conf.get("DOCKER_HOST").unwrap_or("local")),
                        ("libvirt", "libvirt", self.conf.get("LIBVIRT_DEFAULT_URI").unwrap_or("qemu:///system")),
                    ] {
                        ui.label(RichText::new(format!("{label} {conn}")).size(11.0).color(ACCENT).monospace())
                            .on_hover_text(if self.conf.flavor() == flavor { "WinApps uses this engine" } else { "Connection (Settings)" });
                    }
                });
            });

        egui::CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin::same(24))).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.saved.tab.clone() {
                Tab::Apps => self.apps_page(ui, &vms),
                Tab::Settings => self.settings_page(ui),
                Tab::NewVm => self.new_vm_page(ui, &vms),
                Tab::Vm(n) => match vms.iter().find(|v| v.name == n) {
                    Some(vm) => self.vm_page(ui, vm),
                    None => hint(ui, format!("Loading {n}…")),
                },
            });
        });

        self.confirm_modal(&ctx);
        self.toasts_ui(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.saved);
    }
}

const ICON_SVG: &str = include_str!("../assets/winapps-gui.svg");

/// On Wayland a window's icon is that of the .desktop file named after its app id (KDE shows a generic one
/// otherwise): this keeps ~/.local/share/applications/winapps-gui.desktop and the icon current. NoDisplay: it isn't
/// a menu entry.
fn install_desktop_entry() {
    let share = home().join(".local/share");
    let icon = share.join("icons/hicolor/scalable/apps/winapps-gui.svg");
    // (an AppImage runs from a mount that changes on every start: name the AppImage file itself)
    let exe = std::env::var("APPIMAGE")
        .ok()
        .or_else(|| std::env::current_exe().ok().map(|p| p.display().to_string()))
        .unwrap_or_else(|| "winapps-gui".into());
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=WinApps Wrapper\nComment=WinApps and its Windows VMs\nExec=\"{exe}\"\n\
         Icon={}\nStartupWMClass=winapps-gui\nNoDisplay=true\n",
        icon.display()
    );
    for (path, data) in [(icon.clone(), ICON_SVG.to_string()), (share.join("applications/winapps-gui.desktop"), entry)] {
        if std::fs::read_to_string(&path).ok().as_deref() != Some(data.as_str()) {
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            if let Err(e) = std::fs::write(&path, data) {
                eprintln!("{}: {e}", path.display());
            }
        }
    }
}

/// KDE opens new windows centred, so WinApps windows land on top of each other. A KWin rule gives just
/// them "Minimal overlapping": Looking Glass windows by WinApps' window classes, FreeRDP's SDL windows by
/// the Windows app ids they carry (an AUMID with "!" or an exe path with "\", which no Linux app id has).
/// ponytail: classes come from the desktop entries at GUI start; apps added later match after a restart.
fn kwin_placement_rule() {
    const GROUP: &str = "winapps-placement";
    let run = |args: &[&str]| std::process::Command::new(args[0]).args(&args[1..]).output().ok();
    if run(&["kreadconfig6", "--help"]).is_none() {
        return; // not KDE
    }
    let mut classes = vec!["looking-glass-client".to_string(), "com.freerdp.client.sdl3".to_string()];
    for e in std::fs::read_dir(home().join(".local/share/applications")).into_iter().flatten().flatten() {
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        if text.lines().any(|l| l.starts_with("Exec=") && l.contains("winapps ")) {
            classes.extend(text.lines().filter_map(|l| l.strip_prefix("StartupWMClass=")).map(str::to_string));
        }
    }
    let esc = |s: &str| s.chars().flat_map(|c| if r"\.^$|?*+()[]{}".contains(c) { vec!['\\', c] } else { vec![c] }).collect::<String>();
    let regex = format!("^(?:{})$|!|\\\\", classes.iter().map(|c| esc(c)).collect::<Vec<_>>().join("|"));
    let rules = run(&["kreadconfig6", "--file", "kwinrulesrc", "--group", "General", "--key", "Order"])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let mut rules: Vec<&str> = rules.split(',').filter(|s| !s.is_empty()).collect();
    if !rules.contains(&GROUP) {
        rules.push(GROUP);
    }
    let w = |group: &str, key: &str, val: &str| {
        run(&["kwriteconfig6", "--file", "kwinrulesrc", "--group", group, "--key", key, val]);
    };
    for (k, v) in [
        ("Description", "WinApps: open windows without overlapping"),
        ("wmclass", regex.as_str()),
        ("wmclassmatch", "3"), // regular expression
        ("wmclasscomplete", "false"),
        ("placement", "4"),     // Smart: "Minimal overlapping"
        ("placementrule", "2"), // force
    ] {
        w(GROUP, k, v);
    }
    w("General", "Order", &rules.join(","));
    run(&["dbus-send", "--session", "--dest=org.kde.KWin", "--type=method_call", "/KWin", "org.kde.KWin.reconfigure"]);
}

/// Whether any of these folders (searched to any depth) holds a font file fontconfig would load. eframe's system font
/// fallback panics, and takes the GUI down, when fontconfig has no font at all (fontique unwraps its NoMatch).
fn has_fonts(dirs: &[std::path::PathBuf]) -> bool {
    fn walk(d: &std::path::Path) -> bool {
        std::fs::read_dir(d).into_iter().flatten().flatten().any(|e| {
            let p = e.path();
            let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
            if p.is_dir() {
                walk(&p)
            } else {
                [".ttf", ".otf", ".ttc", ".otc", ".pfb", ".pfa", ".woff", ".woff2", ".pcf", ".pcf.gz"].iter().any(|x| name.ends_with(x))
            }
        })
    }
    dirs.iter().any(|d| walk(d))
}

/// fontconfig's font folders: XDG_DATA_DIRS/fonts (on NixOS too), ~/.local/share/fonts, ~/.fonts.
fn font_dirs() -> Vec<std::path::PathBuf> {
    let data = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or("/usr/local/share:/usr/share".into());
    let mut dirs: Vec<std::path::PathBuf> = data.split(':').filter(|d| !d.is_empty()).map(|d| std::path::Path::new(d).join("fonts")).collect();
    dirs.extend([home().join(".local/share/fonts"), home().join(".fonts")]);
    dirs
}

fn main() -> eframe::Result {
    install_desktop_entry();
    std::thread::spawn(kwin_placement_rule);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WinApps")
            .with_app_id("winapps-gui")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/winapps-gui.png")).unwrap_or_default())
            .with_inner_size([1320.0, 900.0])
            .with_min_inner_size([980.0, 640.0]),
        // glyphs egui's own fonts lack come from the system's, if it has any (see has_fonts)
        system_font_fallback: has_fonts(&font_dirs()),
        ..Default::default()
    };
    eframe::run_native(
        "winapps-gui",
        opts,
        Box::new(|cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            style(&cc.egui_ctx);
            let mut saved: Saved = cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
            // (an AppImage's path changes on every run)
            if !std::path::Path::new(&saved.driver_setup).is_file() {
                saved.driver_setup = newest_driver_setup();
            }
            let conf = Conf::load();
            if !conf_path().exists() {
                saved.tab = Tab::NewVm;
            }
            let shared = Arc::new(Mutex::new(Shared::default()));
            let ctx = cc.egui_ctx.clone();
            spawn_sampler(shared.clone(), move || ctx.request_repaint());
            Ok(Box::new(Gui {
                saved,
                shared,
                conf,
                host_usb: vec![],
                apps: list_apps(),
                apps_vm: String::new(),
                found: Default::default(),
                filter: String::new(),
                manual: String::new(),
                toasts: Default::default(),
                busy: Default::default(),
                usb_pick: None,
                confirm: (!winapps_installed()).then(|| Confirm::InstallWinApps(winapps_install_cmd(true))),
                edit: None,
                vram: Default::default(),
                parts: Default::default(),
                host_checks: Default::default(),
                snap_name: String::new(),
                share: Default::default(),
                settings: HashMap::new(),
                wizard: Wizard {
                    kind: Kind::Docker,
                    version: "11".into(),
                    ram_gb: 8.min(host_ram_gb() / 2).max(4),
                    cores: 4.min(host_cores()),
                    disk_gb: 64,
                    user: "MyWindowsUser".into(),
                    pass: String::new(),
                    use_for_wa: true,
                    picked: false,
                    win: libvirt::Win::W11,
                    key: libvirt::Win::W11.pro_key().into(),
                    vm_name: "Windows".into(),
                    iso_vol: String::new(),
                    iso_file: String::new(),
                    pool_isos: None,
                },
                prev_state: HashMap::new(),
            }))
        }),
    )
}

#[test]
fn bytes_uses_iec_units() {
    assert_eq!(bytes(512.0), "512 B");
    assert_eq!(bytes(256.0 * 1024.0), "256.0 KiB");
    assert_eq!(bytes(8.0 * 1024.0 * 1024.0 * 1024.0), "8.0 GiB");
}

#[test]
fn has_fonts_needs_a_font_file() {
    let d = std::env::temp_dir().join(format!("winapps-gui-fonts-{}", std::process::id()));
    std::fs::create_dir_all(d.join("X11/encodings")).unwrap();
    std::fs::write(d.join("X11/encodings/iso8859-1.enc.gz"), "").unwrap();
    assert!(!has_fonts(std::slice::from_ref(&d)), "an encodings file isn't a font");
    std::fs::create_dir_all(d.join("TTF")).unwrap();
    std::fs::write(d.join("TTF/DejaVuSans.ttf"), "").unwrap();
    assert!(has_fonts(std::slice::from_ref(&d)));
    assert!(!has_fonts(&[d.join("missing")]));
    std::fs::remove_dir_all(&d).unwrap();
}
