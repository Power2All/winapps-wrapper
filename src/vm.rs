//! The VM tab: header with power buttons, live charts, storage and the setting cards.
use crate::*;
use std::path::PathBuf;

/// Area chart of the last samples (newest right). `max` None: scaled to the largest value.
fn sparkline(ui: &mut Ui, height: f32, series: &[(&Hist, Color32)], max: Option<f32>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter_at(rect);
    for f in [0.25, 0.5, 0.75] {
        p.hline(rect.x_range(), rect.bottom() - rect.height() * f, Stroke::new(1.0, LINE.gamma_multiply(0.5)));
    }
    let m = max.unwrap_or_else(|| series.iter().flat_map(|(h, _)| h.0.iter().copied()).fold(1.0, f32::max) * 1.15);
    let step = rect.width() / (HIST - 1) as f32;
    for (h, c) in series {
        let n = h.0.len();
        let pts: Vec<_> = h.0.iter().enumerate()
            .map(|(i, v)| pos2(rect.right() - (n - 1 - i) as f32 * step, rect.bottom() - (v / m).clamp(0.0, 1.0) * rect.height()))
            .collect();
        if pts.len() < 2 {
            continue;
        }
        let mut mesh = egui::Mesh::default();
        for (i, pt) in pts.iter().enumerate() {
            mesh.colored_vertex(*pt, c.gamma_multiply(0.35));
            mesh.colored_vertex(pos2(pt.x, rect.bottom()), c.gamma_multiply(0.0));
            if i > 0 {
                let k = (i * 2) as u32;
                mesh.add_triangle(k - 2, k - 1, k);
                mesh.add_triangle(k - 1, k, k + 1);
            }
        }
        p.add(mesh);
        p.add(egui::Shape::line(pts, Stroke::new(2.0, *c)));
    }
}

struct Stat<'a> {
    title: &'a str,
    value: String,
    sub: String,
    series: Vec<(&'a Hist, Color32)>,
    max: Option<f32>,
}

fn stat_card(ui: &mut Ui, s: &Stat) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(s.title).size(12.5).color(DIM).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(&s.value).size(20.0).strong().color(s.series[0].1));
            });
        });
        // one line, cut off with "…"; egui shows the whole text on hover
        ui.add(egui::Label::new(RichText::new(&s.sub).size(12.0).color(DIM)).truncate());
        sparkline(ui, 70.0, &s.series, s.max);
    });
}

fn usage_bar(ui: &mut Ui, label: &str, used: u64, total: u64, note: &str) {
    let f = used as f32 / total.max(1) as f32;
    let color = if f > 0.9 { RED } else if f > 0.75 { AMBER } else { ACCENT };
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).strong());
        ui.label(RichText::new(note).color(DIM).size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(format!("{} / {}", bytes(used as f64), bytes(total as f64))).color(DIM));
        });
    });
    ui.add(egui::ProgressBar::new(f).fill(color).desired_height(8.0).corner_radius(4));
}

fn gb(s: Option<String>) -> Option<u32> {
    s?.trim().trim_end_matches(['G', 'g', 'B']).parse().ok()
}

type CardFn = fn(&mut Gui, &mut Ui, &Vm);

/// The Resources card's edits for one VM.
pub struct Edit {
    vm: String,
    cores: u32,
    ram: u32,
    disk: u32,
    /// None: not read from Windows yet; Some(None): auto
    vram: Option<Option<u32>>,
}

/// A full-width list row: `text` fills the left, `buttons` sit on the right (first added = rightmost).
fn row(ui: &mut Ui, buttons: impl FnOnce(&mut Ui), text: impl FnOnce(&mut Ui)) {
    ui.separator();
    // a fixed row height: centering in an unbounded layout would push the buttons far down
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        buttons(ui);
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            text(ui)
        });
    });
}

impl Gui {
    pub fn vm_page(&mut self, ui: &mut Ui, vm: &Vm) {
        let name = vm.name.as_str();
        let is_wa = self.conf.wa_vm() == vm.name;

        // header
        ui.horizontal(|ui| {
            page_title(ui, name);
            pill(ui, vm.state_text(), state_color(vm));
            if is_wa {
                pill(ui, "WinApps VM", ACCENT);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let big = |t: &str, c: Color32| egui::Button::new(RichText::new(t).color(Color32::WHITE).strong()).fill(c);
                let gray = Color32::from_rgb(60, 72, 104);
                let mut act = |ui: &mut Ui, label: &str, color: Color32, action: &'static str| {
                    if ui.add(big(label, color)).clicked() {
                        if action == "destroy" {
                            self.confirm = Some(Confirm::ForceOff(name.into(), vm.kind));
                        } else {
                            self.power(name, vm.kind, action, &format!("{} {name}", label.trim_start_matches(|c: char| !c.is_alphabetic())));
                        }
                    }
                };
                match vm.state {
                    0 => act(ui, "▶  Create & install", GREEN.gamma_multiply(0.75), "start"),
                    5 | 6 => act(ui, "▶  Start", GREEN.gamma_multiply(0.75), "start"),
                    3 | 7 => {
                        act(ui, "■  Force off", RED.gamma_multiply(0.6), "destroy");
                        act(ui, "▶  Resume", GREEN.gamma_multiply(0.75), "resume");
                    }
                    _ => {
                        act(ui, "■  Force off", RED.gamma_multiply(0.6), "destroy");
                        act(ui, "⏻  Shut down", gray, "shutdown");
                        act(ui, "⟳  Reboot", gray, "reboot");
                        act(ui, "⏸  Pause", gray, "suspend");
                    }
                }
            });
        });
        let mut facts = vec![format!("{} · {}", vm.kind.flavor(), if vm.kind.is_container() { container::NAME } else { name })];
        if !vm.os.is_empty() {
            facts.push(vm.os.clone());
        }
        if vm.vcpus > 0 {
            facts.push(format!("{} vCPU", vm.vcpus));
        }
        if vm.mem_max > 0 {
            facts.push(format!("{} RAM", bytes(vm.mem_max as f64)));
        }
        if !vm.ip.is_empty() {
            facts.push(vm.ip.clone());
        }
        if vm.kind.is_container() {
            facts.push("screen: http://127.0.0.1:8006".into());
        }
        hint(ui, facts.join("  ·  "));
        ui.add_space(10.0);

        // live statistics
        if vm.running() {
            let mut stats = vec![
                Stat { title: "CPU", value: format!("{:.0}%", vm.cpu.last()), sub: format!("of {} vCPUs", vm.vcpus), series: vec![(&vm.cpu, ACCENT)], max: Some(100.0) },
                Stat {
                    title: "MEMORY",
                    value: format!("{:.0}%", vm.mem.last()),
                    sub: format!("{} / {}{}", bytes(vm.mem_used as f64), bytes(vm.mem_total as f64), vm.mem_note),
                    series: vec![(&vm.mem, PURPLE)],
                    max: Some(100.0),
                },
            ];
            let host = vm.gpu_info.as_ref().map(|g| {
                let name = g.name.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ");
                match g.vm_util {
                    Some(_) => format!("{name} · VM {:.0} MiB VRAM · host {:.0}%", g.vm_vram_mb, g.host_util),
                    None => format!("{name} · host {:.0}%", g.host_util),
                }
            });
            stats.push(Stat {
                title: "GPU",
                value: if vm.gpu_guest || vm.gpu_info.is_some() { format!("{:.0}%", vm.gpu.last()) } else { "–".into() },
                sub: match (vm.gpu_guest, host) {
                    (true, Some(_)) => {
                        let g = vm.gpu_info.as_ref().unwrap();
                        let name = g.name.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ");
                        format!("in Windows · {name} · VM {:.0} MiB VRAM on host · host {:.0}%", g.vm_vram_mb, g.host_util)
                    }
                    (true, None) => "in Windows".into(),
                    (false, Some(h)) if vm.gpu_info.as_ref().is_some_and(|g| g.vm_util.is_some()) => h,
                    (false, Some(h)) => format!("whole host GPU · {h}"),
                    (false, None) => "no GPU statistics".into(),
                },
                series: vec![(&vm.gpu, GREEN)],
                max: Some(100.0),
            });
            stats.push(Stat {
                title: "DISK I/O",
                value: bytes((vm.disk_rd.last() + vm.disk_wr.last()) as f64) + "/s",
                sub: format!("read {}/s · write {}/s", bytes(vm.disk_rd.last() as f64), bytes(vm.disk_wr.last() as f64)),
                series: vec![(&vm.disk_rd, CYAN), (&vm.disk_wr, PINK)],
                max: None,
            });
            stats.push(Stat {
                title: "NETWORK",
                value: bytes((vm.net_rx.last() + vm.net_tx.last()) as f64) + "/s",
                sub: format!("down {}/s · up {}/s", bytes(vm.net_rx.last() as f64), bytes(vm.net_tx.last() as f64)),
                series: vec![(&vm.net_rx, AMBER), (&vm.net_tx, GREEN)],
                max: None,
            });
            // as many per row as fit, spread evenly so the last row isn't half empty
            let fit = ((ui.available_width() / 260.0).floor() as usize).clamp(1, stats.len());
            let per_row = stats.len().div_ceil(stats.len().div_ceil(fit));
            for row in stats.chunks(per_row) {
                ui.columns(row.len(), |c| {
                    for (i, s) in row.iter().enumerate() {
                        stat_card(&mut c[i], s);
                    }
                });
            }
            if !vm.kind.is_container() && vm.mem_note.contains("balloon") {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Windows doesn't report its memory use: the VirtIO balloon driver isn't installed.").color(AMBER));
                        let busy = self.busy.lock().unwrap().is_some();
                        let r = ui.add_enabled(!busy && has("7z") && virtio_iso().is_some(), egui::Button::new(RichText::new("⬇ Install balloon driver").strong()));
                        let r = r.on_hover_text("From the virtio-win ISO, through the guest agent: pnputil + the BalloonService")
                            .on_disabled_hover_text("Needs 7z and the virtio-win ISO in /usr/share/virtio-win or ~/.cache/winapps-shareframe/dl (and no other install running)");
                        if r.clicked() {
                            let (uri, n, os, busy) = (self.conf.uri(), vm.name.clone(), vm.os.clone(), self.busy.clone());
                            *busy.lock().unwrap() = Some(("Installing the balloon driver".into(), 0.5));
                            self.bg("Balloon driver", move || {
                                let r = install_balloon(&uri, &n, &os);
                                *busy.lock().unwrap() = None;
                                r
                            });
                        }
                    });
                });
                ui.add_space(8.0);
            }
        } else {
            card(ui, |ui| {
                hint(ui, match vm.state {
                    0 => "The container doesn't exist yet. “Create & install” runs compose up: Windows installs itself (watch it at http://127.0.0.1:8006).",
                    _ => "The VM is not running. Live statistics appear once it starts.",
                });
            });
        }
        ui.add_space(8.0);

        card(ui, |ui| {
            heading(ui, "🖴", "Storage");
            for d in &vm.disks {
                usage_bar(ui, &d.dev, d.allocation, d.capacity, &format!("{} · allocated on host", d.path));
            }
            for f in &vm.fs {
                usage_bar(ui, &f.mount, f.used, f.total, "used in Windows");
            }
            if vm.running() && vm.fs.is_empty() && !vm.kind.is_container() {
                hint(ui, "Windows drive usage needs the QEMU guest agent in Windows.");
            }
            if vm.disks.is_empty() && vm.state == 0 {
                hint(ui, "No disk yet.");
            }
        });
        ui.add_space(8.0);

        let half = |ui: &mut Ui, me: &mut Gui, cards: &[CardFn]| {
            for pair in cards.chunks(2) {
                ui.columns(2, |c| {
                    pair[0](me, &mut c[0], vm);
                    if let Some(f) = pair.get(1) {
                        f(me, &mut c[1], vm);
                    }
                });
                ui.add_space(8.0);
            }
        };
        half(ui, self, &[Gui::display_card, Gui::resources_card]);
        self.usb_card(ui, vm);
        ui.add_space(8.0);
        if !vm.kind.is_container() {
            self.snapshots_card(ui, vm);
            ui.add_space(8.0);
        }
        self.shares_card(ui, vm);
        ui.add_space(8.0);
        if !vm.kind.is_container() {
            self.updates_card(ui, vm);
            ui.add_space(8.0);
        }
        match vm.kind.is_container() {
            true => half(ui, self, &[Gui::maintenance_card]),
            false => half(ui, self, &[Gui::driver_card, Gui::maintenance_card]),
        }
    }

    // ------------------------------------------------------------ viewer

    fn display_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            heading(ui, "🖵", "Viewer & WinApps");
            if self.conf.wa_vm() != vm.name {
                hint(ui, format!("WinApps uses “{}”. Viewer settings apply to that VM.", self.conf.wa_vm()));
                if ui.button("★ Use this VM for WinApps").on_hover_text("Sets WAFLAVOR/VM_NAME and swaps in this VM's user, password and viewer").clicked() {
                    self.use_for_winapps(&vm.name, vm.kind);
                }
            } else {
                let lg_ok = self.conf.lg_script().is_some() && !vm.kind.is_container();
                let lg = self.conf.get("WAVIEWER") == Some("looking-glass");
                ui.horizontal(|ui| {
                    ui.label("Apps open with:");
                    if ui.selectable_label(!lg, "RDP (FreeRDP)").on_hover_text("WinApps' default: RemoteApp windows over RDP").clicked() && lg {
                        self.set_viewer(false, vm);
                    }
                    let r = ui.add_enabled(lg_ok, egui::Button::selectable(lg, "Looking Glass"));
                    let r = if lg_ok {
                        r.on_hover_text("Frames straight from the vGPU through shared memory")
                    } else if vm.kind.is_container() {
                        r.on_disabled_hover_text("Looking Glass needs a libvirt VM (IVSHMEM + guest agent)")
                    } else {
                        r.on_disabled_hover_text("Needs the winapps-shareframe add-on: WA_LOOKINGGLASS in winapps.conf")
                    };
                    if r.clicked() && !lg {
                        self.set_viewer(true, vm);
                    }
                });
                if lg {
                    let mut per_app = self.conf.get("LG_PER_APP") == Some("1");
                    if ui.checkbox(&mut per_app, "One Linux window per app").on_hover_text("Needs the IDD with LG_MONITORS ≥ 2").changed() {
                        self.set_conf("LG_PER_APP", Some(if per_app { "1" } else { "0" }));
                    }
                    if let Some(sh) = self.conf.lg_script().and_then(|p| Some(p.parent()?.join("kvmfr.sh"))).filter(|p| p.exists()) {
                        let mut on = vm.kvmfr;
                        let r = ui.checkbox(&mut on, "Low-latency frames (kvmfr module)").on_hover_text(
                            "Optional, for games: the client hands frames to the GPU without copying them first.\n\
                             Opens a terminal running kvmfr.sh (asks for sudo): a DKMS kernel module, a udev rule, \
                             libvirt's device list and the VM's shared memory devices.",
                        );
                        if r.changed() {
                            self.terminal(&if on { sq(&sh) } else { format!("{} --remove", sq(&sh)) });
                        }
                        if vm.running() && vm.kvmfr != vm.kvmfr_live {
                            hint(ui, "Applies at the VM's next start.");
                        }
                    }
                    hint(ui, "Looking Glass needs Windows' automatic sign-in, RDP needs it off. Switching sets it through the guest agent; restart Windows afterwards.");
                    if ui.add_enabled(vm.running(), egui::Button::new("Apply sign-in mode in Windows")).clicked() {
                        self.apply_signin(true, &vm.name);
                    }
                } else {
                    let scale = self.conf.get("RDP_SCALE").unwrap_or("100").to_string();
                    egui::ComboBox::from_label("RDP scale").selected_text(format!("{scale}%")).show_ui(ui, |ui| {
                        for s in ["100", "140", "180"] {
                            if ui.selectable_label(scale == s, format!("{s}%")).clicked() {
                                self.set_conf("RDP_SCALE", Some(s));
                            }
                        }
                    });
                    let mut ap = self.conf.get("AUTOPAUSE") == Some("on");
                    if ui.checkbox(&mut ap, "Pause the VM when no app is open").on_hover_text("AUTOPAUSE; the delay is in Settings").changed() {
                        self.set_conf("AUTOPAUSE", Some(if ap { "on" } else { "off" }));
                    }
                    if self.conf.lg_script().is_some() && !vm.kind.is_container() && ui.add_enabled(vm.running(), egui::Button::new("Apply sign-in mode in Windows")).clicked() {
                        self.apply_signin(false, &vm.name);
                    }
                }
            }
            if !vm.kind.is_container() {
                ui.separator();
                let mut auto = vm.autostart;
                if ui.checkbox(&mut auto, "Start this VM when the host boots").changed() {
                    let args: &[&str] = if auto { &["autostart", &vm.name] } else { &["autostart", "--disable", &vm.name] };
                    self.virsh_bg("Autostart", args);
                }
            }
        });
    }

    /// Looking Glass needs Windows' automatic sign-in, RDP needs it off, and either takes a Windows restart: asks
    /// whether to restart now, later, or not to switch at all.
    fn set_viewer(&mut self, lg: bool, vm: &Vm) {
        let viewer = lg.then_some("looking-glass");
        if !vm.running() {
            self.set_conf("WAVIEWER", viewer);
            self.toast("VM is off: press “Apply sign-in mode in Windows” once it runs", true);
            return;
        }
        let (uri, n) = (self.conf.uri(), vm.name.clone());
        let n2 = n.clone();
        let text = if lg {
            "Apps will open with Looking Glass. Windows signs in by itself from now on (Looking Glass shows Windows' own \
             screen session), which takes a Windows restart."
        } else {
            "Apps will open with RDP. Windows' automatic sign-in is turned off (RDP signs in itself, and takes over the \
             session Looking Glass shows), which takes a Windows restart."
        };
        self.confirm = Some(Confirm::Restart {
            vm: n,
            what: "Viewer",
            text: text.into(),
            conf: vec![("WAVIEWER", viewer)],
            apply: Box::new(move || signin(&uri, &n2, lg)),
            restart: Box::new({
                let (uri, n) = (self.conf.uri(), vm.name.clone());
                move || virsh(&uri, &["reboot", &n]).map(|_| "Windows is restarting".into())
            }),
        });
    }

    fn apply_signin(&self, lg: bool, vm: &str) {
        let (uri, vm) = (self.conf.uri(), vm.to_string());
        self.bg("Windows automatic sign-in", move || signin(&uri, &vm, lg).map(|s| format!("{s}; restart Windows to finish switching")));
    }

    // ------------------------------------------------------------ USB

    fn usb_card(&mut self, ui: &mut Ui, vm: &Vm) {
        let host = self.host_usb.clone();
        let container = vm.kind.is_container();
        card(ui, |ui| {
            heading(ui, "🔌", "USB devices");
            let list = self.saved.usb.entry(vm.name.clone()).or_default();
            // devices hooked up outside this app (virt-manager, ...) show up too
            for a in vm.usb_live.iter().chain(&vm.usb_config).filter(|a| a.qid.is_none()) {
                if !list.iter().any(|s| a.matches(&s.key, s.vid, s.pid, &host)) {
                    let key = a.key(&host);
                    let name = host.iter().find(|h| h.key == key).map_or(format!("{:04x}:{:04x}", a.vid, a.pid), |h| h.name.clone());
                    list.push(SavedUsb { key, vid: a.vid, pid: a.pid, name, auto: false });
                }
            }
            ui.horizontal(|ui| {
                let sel = self.usb_pick.as_ref().and_then(|k| host.iter().find(|h| &h.key == k)).map_or("Choose a host device…".into(), |h| h.name.clone());
                egui::ComboBox::from_id_salt("usbpick").width(ui.available_width() - 80.0).selected_text(sel).show_ui(ui, |ui| {
                    for h in host.iter().filter(|h| !list.iter().any(|s| s.key == h.key)) {
                        ui.selectable_value(&mut self.usb_pick, Some(h.key.clone()), format!("{}   ·  port {}  ·  {:04x}:{:04x}", h.name, h.port, h.vid, h.pid));
                    }
                });
                let pick = self.usb_pick.as_ref().and_then(|k| host.iter().find(|h| &h.key == k));
                if ui.add_enabled(pick.is_some(), egui::Button::new("＋ Add")).clicked() {
                    let h = pick.unwrap();
                    list.push(SavedUsb { key: h.key.clone(), vid: h.vid, pid: h.pid, name: h.name.clone(), auto: false });
                    self.usb_pick = None;
                }
            });

            type Job = Box<dyn FnOnce() -> Result<String, String> + Send>;
            let mut jobs: Vec<(String, Job)> = Vec::new();
            let mut remove = None;
            let (uri, vmn, kind) = (self.conf.uri(), vm.name.clone(), vm.kind);
            for s in list.iter_mut() {
                let plugged = host.iter().find(|h| h.key == s.key).cloned();
                let live = vm.usb_live.iter().find(|a| a.matches(&s.key, s.vid, s.pid, &host)).cloned();
                let conf = vm.usb_config.iter().find(|a| a.matches(&s.key, s.vid, s.pid, &host)).cloned();
                // libvirt: vendor:product, plus the bus address only when identical devices are plugged in
                let dup = host.iter().filter(|h| (h.vid, h.pid) == (s.vid, s.pid)).count() > 1;
                let spec = Attached { vid: s.vid, pid: s.pid, addr: plugged.as_ref().filter(|_| dup).map(|h| (h.bus, h.dev)), qid: None };
                let (name, key) = (s.name.clone(), s.key.clone());
                let where_ = plugged.as_ref().map_or(" · not plugged in".into(), |h| format!(" · port {}", h.port));
                let sub = RichText::new(format!("{:04x}:{:04x}{where_}", s.vid, s.pid)).size(11.5).color(if plugged.is_some() { DIM } else { AMBER });
                row(
                    ui,
                    |ui| {
                        if ui.small_button("✕").on_hover_text("Remove from this list (and from the VM)").clicked() {
                            remove = Some(s.key.clone());
                            let (uri, vmn, key) = (uri.clone(), vmn.clone(), s.key.clone());
                            let (live, conf) = (live.clone(), conf.clone());
                            jobs.push((
                                format!("Remove {}", s.name),
                                Box::new(move || {
                                    if container {
                                        if live.is_some() {
                                            container::usb_detach(kind, &key)?;
                                        }
                                    } else {
                                        if let Some(l) = live {
                                            virsh_xml(&uri, "detach-device", &vmn, &l.xml(), "--live")?;
                                        }
                                        if let Some(c) = conf {
                                            virsh_xml(&uri, "detach-device", &vmn, &c.xml(), "--config")?;
                                        }
                                    }
                                    Ok(String::new())
                                }),
                            ));
                        }

                        let mut auto = if container { s.auto } else { conf.is_some() };
                        let r = ui.checkbox(&mut auto, "Auto on start");
                        let tip = if container {
                            "Hooked up when the container starts while this app runs"
                        } else if dup {
                            "Hooked up at every VM start. Identical devices are told apart by USB address: re-tick after replugging"
                        } else {
                            "Hooked up at every VM start (skipped when unplugged), also without this app"
                        };
                        if r.on_hover_text(tip).changed() {
                            if container {
                                s.auto = auto;
                            } else {
                                let (uri, vmn, xml) = (uri.clone(), vmn.clone(), if auto { spec.xml() } else { conf.clone().unwrap_or(spec.clone()).xml() });
                                let verb = if auto { "attach-device" } else { "detach-device" };
                                jobs.push((format!("Auto-connect {}", s.name), Box::new(move || virsh_xml(&uri, verb, &vmn, &xml, "--config").map(|_| String::new()))));
                            }
                        }

                        let mut on = live.is_some();
                        let r = ui.add_enabled(vm.running() && (plugged.is_some() || on), egui::Checkbox::new(&mut on, "Connected"));
                        if r.on_hover_text("Pass it to the running VM now").changed() {
                            let (uri, vmn, key, h, live) = (uri.clone(), vmn.clone(), s.key.clone(), plugged.clone(), live.clone());
                            let spec = spec.clone();
                            jobs.push((
                                format!("{} {}", if on { "Connect" } else { "Disconnect" }, s.name),
                                Box::new(move || match (container, on) {
                                    (true, true) => container::usb_attach(kind, &key, &h.ok_or("not plugged in")?),
                                    (true, false) => container::usb_detach(kind, &key),
                                    (false, true) => virsh_xml(&uri, "attach-device", &vmn, &spec.xml(), "--live"),
                                    (false, false) => virsh_xml(&uri, "detach-device", &vmn, &live.unwrap_or(spec).xml(), "--live"),
                                }.map(|_| String::new())),
                            ));
                        }
                    },
                    |ui| {
                        ui.label(RichText::new(name).strong());
                        ui.label(sub).on_hover_text(format!("identity: {key}"));
                    },
                );
            }
            if let Some(r) = remove {
                list.retain(|s| s.key != r);
            }
            if list.is_empty() {
                hint(ui, "No devices yet. Add one above.");
            }
            if container && !std::fs::read_to_string(container::compose_path()).unwrap_or_default().contains("/dev/bus/usb") {
                ui.label(RichText::new("compose.yaml doesn't pass /dev/bus/usb into the container: add it under devices: and re-create the container.").size(12.0).color(AMBER));
            }
            hint(ui, "Identical devices are told apart by serial number, or by the USB port they're in.");
            for (what, job) in jobs {
                self.bg(&what, job);
            }
        });
    }

    // ------------------------------------------------------------ resources

    fn resources_card(&mut self, ui: &mut Ui, vm: &Vm) {
        let container = vm.kind.is_container();
        if self.edit.as_ref().is_none_or(|e| e.vm != vm.name) {
            let (cores, ram, disk) = if container {
                (
                    container::compose_get("CPU_CORES").and_then(|s| s.parse().ok()).unwrap_or(2),
                    gb(container::compose_get("RAM_SIZE")).unwrap_or(4),
                    gb(container::compose_get("DISK_SIZE")).unwrap_or(64),
                )
            } else {
                (vm.vcpus as u32, (vm.mem_max >> 30) as u32, 0)
            };
            self.edit = Some(Edit { vm: vm.name.clone(), cores: cores.max(1), ram: ram.max(1), disk, vram: None });
        }

        // the vGPU's memory: read from Windows once per run (libvirt VMs with virtio-gpu 3D and the guest agent)
        let gpu = !container && vm.gl;
        let read = if gpu && vm.running() {
            let mut map = self.vram.lock().unwrap();
            if !map.contains_key(&vm.name) {
                map.insert(vm.name.clone(), Err("reading from Windows…".into()));
                let (store, uri, n) = (self.vram.clone(), self.conf.uri(), vm.name.clone());
                std::thread::spawn(move || {
                    let r = gpu_mem(&uri, &n, None);
                    store.lock().unwrap().insert(n, r);
                });
            }
            map.get(&vm.name).cloned()
        } else {
            self.vram.lock().unwrap().remove(&vm.name);
            None
        };
        let e = self.edit.as_mut().unwrap();
        match &read {
            Some(Ok(g)) if e.vram.is_none() => e.vram = Some(g.mb),
            Some(Ok(_)) => {}
            _ => e.vram = None,
        }
        let host_vram = vm.gpu_info.as_ref().map_or(16384, |g| (g.vram_total_mb as u32).max(1024));

        card(ui, |ui| {
            heading(ui, "⚙", "Resources");
            let e = self.edit.as_mut().unwrap();
            let disk0 = gb(container::compose_get("DISK_SIZE")).unwrap_or(0);
            // CPU, memory and disk take effect at boot: changing them under a running VM only invites a mismatch.
            let off = vm.off();
            const LOCKED: &str = "Shut down the VM to change this";
            egui::Grid::new("res").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
                ui.label("CPU cores");
                ui.add_enabled(off, egui::Slider::new(&mut e.cores, 1..=host_cores())).on_disabled_hover_text(LOCKED);
                ui.end_row();
                ui.label("Memory");
                ui.add_enabled(off, egui::Slider::new(&mut e.ram, 1..=host_ram_gb().max(2)).suffix(" GiB")).on_disabled_hover_text(LOCKED);
                ui.end_row();
                if container {
                    ui.label("Disk");
                    ui.add_enabled(off, egui::Slider::new(&mut e.disk, disk0.max(16)..=2048).suffix(" GiB").logarithmic(true))
                        .on_hover_text("Can only grow")
                        .on_disabled_hover_text(LOCKED);
                    ui.end_row();
                }
                if gpu {
                    ui.label("GPU memory").on_hover_text("The vGPU's dedicated video memory as Windows sees it (ShareFrame's GpuMemoryLimitMB)");
                    match (&mut e.vram, &read) {
                        (Some(v), _) => {
                            ui.horizontal(|ui| {
                                let mut auto = v.is_none();
                                if ui.checkbox(&mut auto, "Auto").on_hover_text("What the host GPU reports").changed() {
                                    *v = if auto { None } else { Some(host_vram.min(8192)) };
                                }
                                if let Some(mb) = v {
                                    ui.add(egui::Slider::new(mb, 512..=host_vram.max(*mb)).step_by(256.0).suffix(" MiB").logarithmic(true));
                                }
                            });
                        }
                        (None, Some(Err(why))) => hint(ui, why.clone()),
                        _ => hint(ui, "start the VM to read or change it"),
                    }
                    ui.end_row();
                }
            });
            if let Some(Ok(g)) = &read {
                let shareframe = g.driver.to_lowercase().contains("shareframe");
                ui.label(RichText::new(format!("GPU driver: {}", g.driver)).size(12.0).color(if shareframe { DIM } else { AMBER }))
                    .on_hover_text(if shareframe { "" } else { "The GPU memory setting needs the ShareFrame driver" });
            }

            let (cores, ram, disk, vram) = (e.cores, e.ram, e.disk, e.vram);
            if ui.button("✔ Apply").clicked() {
                self.apply_resources(vm, (cores, ram, disk, disk0), vram, read.clone());
            }
            if !off {
                ui.label(RichText::new(if container {
                    "CPU, memory and disk are locked while the container runs: stop it to change them."
                } else {
                    "CPU and memory are locked while the VM runs: shut it down to change them."
                }).size(12.0).color(AMBER));
            }
            hint(ui, if container {
                "Written to compose.yaml (CPU_CORES, RAM_SIZE, DISK_SIZE)."
            } else {
                "CPU and memory: the VM's config, at the next boot. GPU memory: Windows' registry, at the next Windows restart."
            });
        });
    }

    /// Saves the Resources card's changes; for a running VM, asks whether to restart it now to apply them.
    fn apply_resources(&mut self, vm: &Vm, (cores, ram, disk, disk0): (u32, u32, u32, u32), vram: Option<Option<u32>>, read: Option<Result<GpuMem, String>>) {
        let (uri, n, kind) = (self.conf.uri(), vm.name.clone(), vm.kind);
        let (apply, restart, text): (Job, Job, &str) = if kind.is_container() {
            (
                Box::new(move || {
                    container::compose_set("CPU_CORES", &cores.to_string())?;
                    container::compose_set("RAM_SIZE", &format!("{ram}G"))?;
                    if disk != disk0 {
                        container::compose_set("DISK_SIZE", &format!("{disk}G"))?;
                    }
                    Ok("saved to compose.yaml".into())
                }),
                Box::new(move || container::power(kind, "start").map(|_| "container re-created with the new settings".into())),
                "The container is re-created from compose.yaml: Windows shuts down cleanly (up to 2 minutes) and starts again. C: is kept.",
            )
        } else {
            let cpu_mem = cores as u64 != vm.vcpus || ram as u64 != vm.mem_max >> 30;
            let new_vram = match (vram, read) {
                (Some(want), Some(Ok(g))) if want != g.mb => Some(want),
                _ => None,
            };
            if !cpu_mem && new_vram.is_none() {
                return self.toast("Nothing changed", true);
            }
            let (u, nm, store) = (uri.clone(), n.clone(), self.vram.clone());
            let apply: Job = Box::new(move || {
                let mut done = Vec::new();
                if cpu_mem {
                    let (c, kib) = (cores.to_string(), (ram as u64 * 1048576).to_string());
                    // lowering needs current-then-maximum, raising maximum-then-current: try both orders
                    let _ = virsh(&u, &["setvcpus", &nm, &c, "--config"]);
                    virsh(&u, &["setvcpus", &nm, &c, "--config", "--maximum"])?;
                    virsh(&u, &["setvcpus", &nm, &c, "--config"])?;
                    let _ = virsh(&u, &["setmem", &nm, &kib, "--config"]);
                    virsh(&u, &["setmaxmem", &nm, &kib, "--config"])?;
                    virsh(&u, &["setmem", &nm, &kib, "--config"])?;
                    done.push("CPU and memory saved".to_string());
                }
                if let Some(want) = new_vram {
                    let g = gpu_mem(&u, &nm, Some(want))?;
                    done.push(format!("GPU memory {}", g.mb.map_or("auto".into(), |mb| format!("{mb} MiB"))));
                    store.lock().unwrap().insert(nm, Ok(g));
                }
                Ok(done.join(", "))
            });
            let restart: Job = if cpu_mem {
                Box::new(move || power_cycle(&uri, &n))
            } else {
                Box::new(move || virsh(&uri, &["reboot", &n]).map(|_| "Windows is restarting".into()))
            };
            let text = if cpu_mem {
                "New CPU and memory need a full power cycle: Windows shuts down cleanly, then the VM starts again."
            } else {
                "Windows restarts to load the new GPU memory setting."
            };
            (apply, restart, text)
        };
        if vm.running() {
            self.confirm = Some(Confirm::Restart { vm: vm.name.clone(), what: "Resources", text: text.into(), conf: vec![], apply, restart });
        } else {
            self.bg("Resources", move || apply().map(|a| format!("{a}; applies at the next start")));
        }
    }

    // ------------------------------------------------------------ snapshots

    fn snapshots_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            heading(ui, "📸", "Snapshots");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.snap_name).hint_text("name (optional)").desired_width(ui.available_width() - 150.0));
                if ui.button("📸 Take snapshot").clicked() {
                    let name = self.snap_name.trim().replace(' ', "-");
                    let mut args = vec!["snapshot-create-as", &vm.name];
                    if !name.is_empty() {
                        args.push(&name);
                    }
                    self.virsh_bg("Snapshot", &args);
                    self.snap_name.clear();
                }
            });
            for snap in vm.snapshots.iter().rev() {
                row(
                    ui,
                    |ui| {
                        if ui.small_button("🗑").on_hover_text("Delete").clicked() {
                            self.confirm = Some(Confirm::DeleteSnap(vm.name.clone(), snap.name.clone()));
                        }
                        if ui.button("↶ Revert").clicked() {
                            self.confirm = Some(Confirm::Revert(vm.name.clone(), snap.name.clone()));
                        }
                    },
                    |ui| {
                        ui.label(RichText::new(&snap.name).strong());
                        hint(ui, format!("{} · {}", snap.time, snap.state));
                    },
                );
            }
            if vm.snapshots.is_empty() {
                hint(ui, "No snapshots. Take one before a re-setup or a driver install.");
            }
        });
    }

    // ------------------------------------------------------------ shared folders

    fn shares_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            heading(ui, "📁", "Shared folders");
            if vm.kind.is_container() {
                for (dir, win) in &vm.shares {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(dir).strong());
                        ui.label("→");
                        ui.label(RichText::new(win).monospace());
                    });
                }
                hint(ui, "dockur shares one folder (compose.yaml: ${HOME}:/shared). RDP also maps your home as \\\\tsclient\\home with +home-drive.");
                return;
            }
            // virtiofs devices are part of the VM's config: change them only while it is shut down.
            let off = vm.off();
            let mut remove = None;
            for (dir, tag) in &vm.shares {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(dir).strong());
                    ui.label(RichText::new(format!("→ {tag}")).monospace().color(DIM));
                    if ui.add_enabled(off, egui::Button::new("✕").small()).on_disabled_hover_text("Shut down the VM to remove a share").clicked() {
                        remove = Some(share_xml(dir, tag));
                    }
                });
            }
            if let Some(xml) = remove {
                let (uri, n) = (self.conf.uri(), vm.name.clone());
                self.bg("Remove shared folder", move || virsh_xml(&uri, "detach-device", &n, &xml, "--config").map(|_| "removed; applies at the next boot".into()));
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.share.0).hint_text("/host/folder").desired_width(220.0));
                ui.add(egui::TextEdit::singleline(&mut self.share.1).hint_text("name").desired_width(100.0));
                let ok = off && std::path::Path::new(self.share.0.trim()).is_dir() && !self.share.1.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new("＋ Share")).on_disabled_hover_text(if off { "Pick an existing folder and a name" } else { "Shut down the VM to add a share" }).clicked() {
                    let xml = share_xml(self.share.0.trim(), self.share.1.trim());
                    let (uri, n) = (self.conf.uri(), vm.name.clone());
                    self.bg("Share folder", move || virsh_xml(&uri, "attach-device", &n, &xml, "--config").map(|_| "added; applies at the next boot".into()));
                    self.share = Default::default();
                }
            });
            if !vm.shared_mem {
                ui.label(RichText::new("virtiofs needs shared memory: <memoryBacking><source type='memfd'/><access mode='shared'/></memoryBacking>").size(12.0).color(AMBER));
            }
            hint(ui, "virtiofs: Windows needs WinFsp and the VirtIO-FS service (virtio-win). RDP mode also maps your home as \\\\tsclient\\home.");
        });
    }

    // ------------------------------------------------------------ vGPU driver

    fn driver_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            heading(ui, "🎮", "vGPU driver (ShareFrame)");
            let host_setup = bundled().host_script.clone();
            let libvirt = !vm.kind.is_container();
            ui.horizontal(|ui| {
                ui.label("Host:").on_hover_text("virtio-gpu with 3D, Venus (Direct3D 12, Vulkan) and ShareFrame's virglrenderer, at the VM's next start");
                match (vm.vgpu_host, vm.gl) {
                    (true, _) => pill(ui, "set up", GREEN),
                    (false, true) => pill(ui, "3D only", AMBER),
                    _ => pill(ui, "not set up", AMBER),
                }
                if let Some(script) = &host_setup {
                    let r = ui.add_enabled(libvirt, egui::Button::new("⚙ Set up host"));
                    if r.on_hover_text("gpu-host-setup.sh libvirt: 3D, Venus, ShareFrame's virglrenderer (built once, sudo to install). \
                                        The VM's XML is saved first; it applies when the VM next starts.")
                        .on_disabled_hover_text("libvirt VMs only")
                        .clicked()
                    {
                        self.terminal(&host_setup_cmd(script, &self.conf.uri(), &vm.name));
                        self.parts.lock().unwrap().remove(&vm.name);
                    }
                }
            });
            if host_setup.is_none() {
                hint(ui, "No ShareFrame release found: unpack its ZIP into ~/.local/share/winapps-wrapper/vgpu.");
            }
            if let Some(Ok(g)) = self.vram.lock().unwrap().get(&vm.name) {
                let sf = g.driver.to_lowercase().contains("shareframe");
                ui.horizontal(|ui| {
                    ui.label("Windows:").on_hover_text(&g.driver);
                    pill(ui, if sf { "installed" } else { "not installed" }, if sf { GREEN } else { AMBER });
                });
            }
            ui.horizontal(|ui| {
                ui.label("Setup:");
                ui.add(egui::TextEdit::singleline(&mut self.saved.driver_setup).hint_text("…-setup.exe").desired_width(ui.available_width() - 110.0));
                if ui.button("Newest").on_hover_text("The newest setup of the ShareFrame release").clicked() {
                    self.saved.driver_setup = newest_driver_setup();
                }
            });
            ui.horizontal(|ui| {
                ui.label("GPU memory (MiB, optional):");
                ui.add(egui::TextEdit::singleline(&mut self.saved.gpumem).desired_width(80.0).hint_text("auto"));
            });
            let busy = self.busy.lock().unwrap().clone();
            if let Some((step, f)) = busy {
                ui.add(egui::ProgressBar::new(f).text(step).animate(true).fill(ACCENT));
            } else {
                let setup = PathBuf::from(&self.saved.driver_setup);
                let gpumem = self.saved.gpumem.trim().to_string();
                let valid = setup.is_file() && gpumem.chars().all(|c| c.is_ascii_digit());
                let r = ui.add_enabled(vm.running() && valid, egui::Button::new(RichText::new("⬇  Install into Windows").strong()));
                if r.on_disabled_hover_text("Needs the VM running (with the guest agent), an existing setup file and a numeric GPU memory").clicked() {
                    self.install_driver(vm, setup, gpumem);
                }
            }
            hint(ui, "Copies the setup in through the guest agent and runs it silently (/S). Windows then needs a restart: \
                      shut down and started again, so a changed host setup applies too.");
        });
    }

    fn install_driver(&mut self, vm: &Vm, setup: PathBuf, gpumem: String) {
        let mut text = "The ShareFrame driver is copied into Windows and installed silently, which takes a few minutes. \
                        Windows loads it after a restart: it shuts down and starts again."
            .to_string();
        if !vm.vgpu_host {
            text += " The host isn't set up for it yet (⚙ Set up host): until then Windows has no 3D, Direct3D 12 or Vulkan.";
        }
        self.windows_job(vm, "vGPU driver install", text, vec![Part::Vgpu(setup, gpumem)]);
    }

    /// Asks (restart now / later / cancel), then installs the parts in Windows one after the other, then restarts
    /// Windows (shut down and started, so host-side changes apply too).
    fn windows_job(&mut self, vm: &Vm, what: &'static str, text: String, parts: Vec<Part>) {
        let (uri, busy, n, cache) = (self.conf.uri(), self.busy.clone(), vm.name.clone(), self.parts.clone());
        let apply: Job = Box::new(move || {
            let set = |s: &str, f: f32| *busy.lock().unwrap() = Some((s.into(), f));
            set("Starting…", 0.0);
            let k = parts.len() as f32;
            let mut done = Vec::new();
            let r = (|| {
                for (i, p) in parts.iter().enumerate() {
                    let step = |s: &str, f: f32| set(s, (i as f32 + f) / k);
                    done.push(match p {
                        Part::Vgpu(setup, gpumem) => install_vgpu(&uri, &n, setup, gpumem, &step)?,
                        Part::LgIdd(dir) => install_lg_idd(&uri, &n, dir, &step)?,
                        Part::LaunchApp(src) => update_launch_app(&uri, &n, src)?,
                    });
                }
                Ok(done.join(", "))
            })();
            *busy.lock().unwrap() = None;
            cache.lock().unwrap().remove(&n); // read what Windows has again
            r
        });
        let (uri, n) = (self.conf.uri(), vm.name.clone());
        self.confirm = Some(Confirm::Restart {
            vm: vm.name.clone(),
            what,
            text,
            conf: vec![],
            apply,
            restart: Box::new(move || power_cycle(&uri, &n)),
        });
    }

    // ------------------------------------------------------------ updates

    fn updates_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                heading(ui, "⬆", "Drivers & updates");
                if vm.running() && ui.small_button("⟳").on_hover_text("Read again what Windows has").clicked() {
                    self.parts.lock().unwrap().remove(&vm.name);
                }
            });
            let b = bundled();
            // what Windows has: read once per run while it runs
            let read = if vm.running() {
                let mut map = self.parts.lock().unwrap();
                if !map.contains_key(&vm.name) {
                    map.insert(vm.name.clone(), Err("reading from Windows…".into()));
                    let (store, uri, n) = (self.parts.clone(), self.conf.uri(), vm.name.clone());
                    std::thread::spawn(move || {
                        let r = win_parts(&uri, &n);
                        store.lock().unwrap().insert(n, r);
                    });
                }
                map.get(&vm.name).cloned()
            } else {
                None
            };
            let w = match &read {
                Some(Ok(w)) => Some(w.clone()),
                Some(Err(e)) => {
                    hint(ui, format!("Windows: {e}"));
                    None
                }
                None => {
                    hint(ui, "Start the VM to see what Windows has installed.");
                    None
                }
            };
            let stamp = std::fs::read_to_string(host_setup_stamp()).ok().map(|s| s.trim().to_string());
            let mut outdated: Vec<Part> = Vec::new();
            let mut lg_install = None;
            egui::Grid::new("parts").num_columns(4).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
                ui.label(RichText::new("Part").color(DIM));
                ui.label(RichText::new("Installed").color(DIM));
                ui.label(RichText::new("This version ships").color(DIM));
                ui.label("");
                ui.end_row();

                // ShareFrame vGPU driver: only ShareFrame's counts (another GPU driver: install it in the card below)
                ui.label("vGPU driver (ShareFrame)");
                let have = w.as_ref().and_then(|w| w.vgpu.clone().filter(|_| w.vgpu_name.to_lowercase().contains("shareframe")));
                ui.label(w.as_ref().map_or("–".into(), |_| have.clone().unwrap_or("not installed".into())));
                ui.label(b.vgpu_ver.clone().unwrap_or("–".into()));
                match (&w, &have, &b.vgpu_ver, &b.vgpu_setup) {
                    (Some(_), Some(h), Some(v), Some(setup)) if h != v => {
                        pill(ui, "update", AMBER);
                        outdated.push(Part::Vgpu(setup.clone(), self.saved.gpumem.trim().to_string()));
                    }
                    (Some(_), Some(_), Some(_), _) => pill(ui, "up to date", GREEN),
                    _ => {
                        ui.label("");
                    }
                }
                ui.end_row();

                ui.label("Looking Glass driver");
                let have = w.as_ref().and_then(|w| w.lg_idd.clone());
                let running = w.as_ref().is_some_and(|w| w.lg_idd_ok);
                ui.label(w.as_ref().map_or("–".into(), |_| match &have {
                    Some(h) if !running => format!("{h} (not running)"),
                    Some(h) => h.clone(),
                    None => "not installed".into(),
                }));
                ui.label(b.lg_idd.as_ref().map_or("–".into(), |l| l.1.clone()));
                match (&w, &have, &b.lg_idd) {
                    (Some(_), Some(h), Some((dir, v))) if h != v || !running => {
                        pill(ui, "update", AMBER);
                        outdated.push(Part::LgIdd(dir.clone()));
                    }
                    (Some(_), Some(_), Some(_)) => pill(ui, "up to date", GREEN),
                    (Some(_), None, Some((dir, _))) => {
                        let r = ui.add_enabled(self.busy.lock().unwrap().is_none(), egui::Button::new("⬇ Install"));
                        if r.on_hover_text("Looking Glass' Windows driver: a virtual monitor per app, its helper and the mouse filter").clicked() {
                            lg_install = Some(dir.clone());
                        }
                    }
                    _ => {
                        ui.label("");
                    }
                }
                ui.end_row();

                ui.label("App launch script");
                let have = w.as_ref().and_then(|w| w.launch_app.clone());
                ui.label(w.as_ref().map_or("–", |_| match (&have, &b.launch_app) {
                    (None, _) => "not set up",
                    (Some(h), Some((_, sha))) if h == sha => "same",
                    (Some(_), _) => "older",
                }))
                .on_hover_text("launch-app.ps1, which starts apps in Windows for Looking Glass mode (set up by Provision Looking Glass)");
                ui.label(if b.launch_app.is_some() { "✓" } else { "–" });
                match (&have, &b.launch_app) {
                    (Some(h), Some((src, sha))) if h != sha => {
                        pill(ui, "update", AMBER);
                        outdated.push(Part::LaunchApp(src.clone()));
                    }
                    (Some(_), Some(_)) => pill(ui, "up to date", GREEN),
                    _ => {
                        ui.label("");
                    }
                }
                ui.end_row();

                ui.label("Host GPU setup").on_hover_text("ShareFrame's virglrenderer and the VM's 3D settings (gpu-host-setup.sh)");
                ui.label(match (vm.vgpu_host, &stamp) {
                    (false, _) => "not set up".into(),
                    (true, Some(s)) => s.clone(),
                    (true, None) => "set up (version unknown)".into(),
                });
                ui.label(b.vgpu_ver.clone().unwrap_or("–".into()));
                match (&b.host_script, &b.vgpu_ver) {
                    (Some(script), Some(v)) if vm.vgpu_host && stamp.as_ref() != Some(v) => {
                        let r = ui.button("⚙ Update host");
                        if r.on_hover_text("Runs gpu-host-setup.sh again in a terminal (sudo when the library changed); applies at the VM's next start").clicked() {
                            self.terminal(&host_setup_cmd(script, &self.conf.uri(), &vm.name));
                        }
                    }
                    (_, Some(_)) if vm.vgpu_host => pill(ui, "up to date", GREEN),
                    _ => {
                        ui.label("");
                    }
                }
                ui.end_row();
            });
            if let Some(dir) = lg_install {
                self.windows_job(
                    vm,
                    "Looking Glass driver install",
                    "Looking Glass' Windows driver is copied in and installed (a minute). It works without a restart; a restart \
                     makes sure every virtual monitor comes up."
                        .into(),
                    vec![Part::LgIdd(dir)],
                );
            }
            let busy = self.busy.lock().unwrap().clone();
            if let Some((step, f)) = busy {
                ui.add(egui::ProgressBar::new(f).text(step).animate(true).fill(ACCENT));
            } else if !outdated.is_empty() {
                let r = ui.add_enabled(vm.running(), egui::Button::new(RichText::new(format!("⬆  Update Windows ({})", outdated.len())).strong()));
                if r.clicked() {
                    let names: Vec<&str> = outdated.iter().map(Part::name).collect();
                    let text = format!(
                        "Updates {} in Windows, one after the other, then restarts Windows (shut down and started) so the \
                         drivers load. Save your work in Windows first.",
                        names.join(", ")
                    );
                    self.windows_job(vm, "Windows update", text, outdated);
                }
            }
        });
    }

    // ------------------------------------------------------------ maintenance

    fn maintenance_card(&mut self, ui: &mut Ui, vm: &Vm) {
        card(ui, |ui| {
            heading(ui, "🛠", "Maintenance");
            let setup = winapps_setup_bin();
            if ui.button("＋ Add apps").on_hover_text("winapps-setup --user --add-apps: detect newly installed Windows programs").clicked() {
                self.terminal(&format!("{setup} --user --add-apps"));
            }
            if ui.button("⟲ Re-run WinApps setup").on_hover_text(self.setup_cmd()).clicked() {
                self.confirm = Some(Confirm::Resetup);
            }
            if vm.kind.is_container() {
                if ui.button("🌐 Show Windows' screen (browser)").on_hover_text("dockur's web viewer: install progress, login screen").clicked() {
                    let _ = spawn("xdg-open", &["http://127.0.0.1:8006"]);
                }
                let r = ui.add(egui::Button::new(RichText::new("♻ Reinstall Windows").color(RED)));
                if r.on_hover_text("compose down -v, then up: a fresh unattended install").clicked() {
                    self.confirm = Some(Confirm::Reinstall(vm.kind));
                }
                if ui.button("📝 Edit compose.yaml").clicked() {
                    let _ = spawn("xdg-open", &[&container::compose_path().to_string_lossy()]);
                }
            } else {
                if let Some(sf) = self.conf.lg_script().and_then(|p| Some(p.parent()?.join("setup-vm.sh"))).filter(|p| p.exists()) {
                    let r = ui.add_enabled(vm.running(), egui::Button::new("🔭 Provision Looking Glass (setup-vm.sh)"));
                    if r.on_hover_text("IVSHMEM, guest agent, SPICE, Looking Glass host, launch task (VM running)").clicked() {
                        self.terminal(&sq(sf));
                    }
                }
                if has("virt-manager") && ui.button("🖥 Open VM console (virt-manager)").on_hover_text("For reinstalling Windows or fixing boot problems").clicked() {
                    let _ = spawn("virt-manager", &["--connect", &self.conf.uri(), "--show-domain-console", &vm.name]);
                }
            }
            if ui.button("📝 Edit winapps.conf").clicked() {
                let _ = spawn("xdg-open", &[&conf_path().to_string_lossy()]);
            }
        });
    }
}

/// Windows' automatic sign-in on (Looking Glass) or off (RDP), through the guest agent.
fn signin(uri: &str, vm: &str, on: bool) -> Result<String, String> {
    let key = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
    let args = ["add", key, "/v", "AutoAdminLogon", "/t", "REG_SZ", "/d", if on { "1" } else { "0" }, "/f"].map(String::from);
    match guest_run(uri, vm, r"C:\Windows\System32\reg.exe", &args, Duration::from_secs(30))? {
        0 => Ok(format!("automatic sign-in turned {}", if on { "on" } else { "off" })),
        c => Err(format!("reg.exe exited with {c}")),
    }
}

/// A part this GUI installs into Windows.
pub enum Part {
    /// the ShareFrame setup, and the GPU memory option (MB, empty: the driver's default)
    Vgpu(PathBuf, String),
    LgIdd(PathBuf),
    LaunchApp(PathBuf),
}

impl Part {
    fn name(&self) -> &'static str {
        match self {
            Part::Vgpu(..) => "the vGPU driver",
            Part::LgIdd(_) => "the Looking Glass driver",
            Part::LaunchApp(_) => "the app launch script",
        }
    }
}

/// gpu-host-setup.sh for a libvirt VM: 3D, Venus and ShareFrame's virglrenderer, with egl-headless on NVIDIA (SPICE's
/// OpenGL console stays black there). Venus needs libvirt's seccomp sandbox off, which takes effect after the libvirt
/// daemon restarts: done here when the script just turned it off (running VMs keep running).
fn host_setup_cmd(script: &std::path::Path, uri: &str, vm: &str) -> String {
    let headless = if std::path::Path::new("/proc/driver/nvidia").exists() { " --headless-gl" } else { "" };
    let restart = if uri.contains("session") {
        "pkill -u \"$USER\" virtqemud"
    } else {
        "sudo systemctl try-restart virtqemud.service libvirtd.service"
    };
    let conf = if uri.contains("session") { "$HOME/.config/libvirt/qemu.conf" } else { "/etc/libvirt/qemu.conf" };
    format!(
        "c={conf}; had=$(grep -Ec '^\\s*seccomp_sandbox\\s*=\\s*0' \"$c\" 2>/dev/null); \
         bash {} libvirt {} --connect {} --venus --seccomp-off --patched-virgl{headless} && \
         {{ [ \"${{had:-0}}\" != 0 ] || ! grep -Eq '^\\s*seccomp_sandbox\\s*=\\s*0' \"$c\" || {{ echo 'Restarting libvirt (running VMs keep running)'; {restart}; }}; }}",
        sq(script),
        sq(vm),
        sq(uri)
    ) + &match &bundled().vgpu_ver {
        // remembered for the update check: the host's part now matches this vGPU release
        Some(v) => format!(" && mkdir -p {} && echo {} > {}", sq(installed()), sq(v), sq(host_setup_stamp())),
        None => String::new(),
    }
}

#[test]
fn host_setup_cmd_is_valid_bash() {
    let c = host_setup_cmd(std::path::Path::new("/x/Host setup/gpu-host-setup.sh"), "qemu:///system", "Win 11");
    println!("{c}");
    let st = std::process::Command::new("bash").args(["-n", "-c", &c]).status().unwrap();
    assert!(st.success(), "{c}");
}
