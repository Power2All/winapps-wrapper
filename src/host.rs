//! Whether this computer can run Windows with an engine (KVM, QEMU and libvirt, Docker, Podman), and the command
//! that installs and sets up what's missing with the distro's package manager. Package names checked in the distros'
//! repositories (2026-12): Arch, Debian 12/13, Ubuntu 22.04/24.04, Fedora, openSUSE Tumbleweed.

use crate::backend::{Kind, has, run};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Family {
    Arch,
    Debian,
    Fedora,
    Suse,
    Gentoo,
    Nix,
}

/// The distro family from /etc/os-release's ID and ID_LIKE.
pub fn family(os_release: &str) -> Option<Family> {
    let ids: Vec<&str> = os_release
        .lines()
        .filter_map(|l| l.strip_prefix("ID=").or_else(|| l.strip_prefix("ID_LIKE=")))
        .flat_map(|v| v.trim_matches('"').split_whitespace())
        .collect();
    let is = |id: &str| ids.contains(&id);
    Some(if is("nixos") {
        Family::Nix
    } else if is("debian") || is("ubuntu") {
        Family::Debian
    } else if is("fedora") || is("rhel") {
        Family::Fedora
    } else if is("arch") {
        Family::Arch
    } else if is("opensuse") || is("suse") {
        Family::Suse
    } else if is("gentoo") {
        Family::Gentoo
    } else {
        return None;
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Item {
    Kvm,
    KvmAccess,
    Qemu,
    Libvirt,
    VirtInstall,
    Uefi,
    Tpm,
    LibvirtRunning,
    LibvirtGroup,
    DefaultNet,
    Docker,
    Compose,
    DockerRunning,
    DockerGroup,
    Podman,
    PodmanCompose,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Ok,
    Missing,
    /// the user is in the group, but this login session isn't yet: log out and back in
    Relogin,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub item: Item,
    pub state: State,
}

impl Item {
    pub fn label(self) -> &'static str {
        match self {
            Item::Kvm => "KVM (hardware virtualization)",
            Item::KvmAccess => "KVM usable without root",
            Item::Qemu => "QEMU",
            Item::Libvirt => "libvirt",
            Item::VirtInstall => "virt-install",
            Item::Uefi => "UEFI firmware (OVMF)",
            Item::Tpm => "Software TPM (swtpm, Windows 11)",
            Item::LibvirtRunning => "libvirt service running",
            Item::LibvirtGroup => "You're in the libvirt group",
            Item::DefaultNet => "libvirt's default network",
            Item::Docker => "Docker",
            Item::Compose => "Docker Compose plugin",
            Item::DockerRunning => "Docker service running",
            Item::DockerGroup => "Docker usable without sudo",
            Item::Podman => "Podman",
            Item::PodmanCompose => "podman-compose",
        }
    }

    /// What the user does when the install can't fix it.
    pub fn hint(self, s: State) -> Option<&'static str> {
        match (self, s) {
            (_, State::Relogin) => Some("added, but not in this login yet: log out and back in"),
            (Item::Kvm, State::Missing) => Some(
                "turn on virtualization (Intel VT-x, AMD-V/SVM) in the BIOS/UEFI setup; in a VM, turn on nested virtualization",
            ),
            (Item::DefaultNet, State::Missing) => Some("not defined: virt-manager → Edit → Connection Details → Virtual Networks"),
            (Item::DockerGroup, State::Missing) => Some("the docker group is root-equivalent; the install adds you to it"),
            _ => None,
        }
    }
}

/// libvirt's connection is this computer's system daemon (not a remote host, not the session daemon).
fn local_system(uri: &str) -> bool {
    uri == "qemu:///system"
}

/// The checks for an engine. `remote`: the engine runs on another computer (only the client tools count here).
/// Runs a few quick commands: call it off the UI thread.
pub fn checks(kind: Kind, uri: &str, remote: bool) -> Vec<Check> {
    let c = |item, ok: bool| Check { item, state: if ok { State::Ok } else { State::Missing } };
    let mut v = Vec::new();
    // (libvirt: qemu+ssh://host/system and qemu://host/system are another computer)
    let local = !remote && (kind != Kind::Libvirt || (!uri.contains('+') && uri.contains(":///")));
    if local {
        v.push(c(Item::Kvm, Path::new("/dev/kvm").exists()));
    }
    match kind {
        Kind::Libvirt => {
            if local {
                v.push(c(Item::Qemu, has("qemu-system-x86_64") || Path::new("/usr/libexec/qemu-kvm").exists()));
            }
            v.push(c(Item::Libvirt, has("virsh")));
            v.push(c(Item::VirtInstall, has("virt-install")));
            if local {
                v.push(c(Item::Uefi, uefi_firmware()));
                v.push(c(Item::Tpm, has("swtpm")));
            }
            if local && local_system(uri) {
                let running = active(&["virtqemud.socket", "virtqemud.service", "libvirtd.socket", "libvirtd.service"]);
                v.push(c(Item::LibvirtRunning, running));
                let g = group("libvirt");
                v.push(Check { item: Item::LibvirtGroup, state: g });
                if running && g == State::Ok && has("virsh") {
                    let net = run("virsh", &["-c", uri, "net-info", "default"]).unwrap_or_default();
                    let yes = |k: &str| net.lines().any(|l| l.starts_with(k) && l.trim_end().ends_with("yes"));
                    v.push(c(Item::DefaultNet, yes("Active:") && yes("Autostart:")));
                }
            }
        }
        Kind::Docker => {
            v.push(c(Item::Docker, has("docker")));
            v.push(c(Item::Compose, has("docker") && run("docker", &["compose", "version"]).is_ok()));
            if local {
                // (docker info works: running and allowed, however that came about)
                let works = has("docker") && run("docker", &["info", "--format", "{{.ServerVersion}}"]).is_ok();
                v.push(c(Item::DockerRunning, works || active(&["docker.service", "docker.socket"])));
                v.push(Check { item: Item::DockerGroup, state: if works { State::Ok } else { group("docker") } });
            }
        }
        Kind::Podman => {
            v.push(c(Item::Podman, has("podman")));
            v.push(c(Item::PodmanCompose, has("podman-compose")));
            if local && Path::new("/dev/kvm").exists() {
                // rootless: QEMU in the container opens /dev/kvm as you
                let rw = std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok();
                v.push(Check { item: Item::KvmAccess, state: if rw { State::Ok } else { group("kvm") } });
            }
        }
    }
    v
}

/// An x86_64 UEFI firmware QEMU (and so libvirt's "--boot uefi") can find through its firmware descriptors.
fn uefi_firmware() -> bool {
    ["/usr/share/qemu/firmware", "/etc/qemu/firmware"].iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()).any(|e| {
        std::fs::read_to_string(e.path()).is_ok_and(|j| j.contains("\"uefi\"") && j.contains("x86_64"))
    })
}

fn active(units: &[&str]) -> bool {
    let mut args = vec!["is-active"];
    args.extend(units);
    // (exits non-zero unless all are active: read the lines)
    let out = std::process::Command::new("systemctl").args(&args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    out.unwrap_or_default().lines().any(|l| l.trim() == "active")
}

/// In the group in this login session; or only in the group database (log out and back in); or not.
fn group(g: &str) -> State {
    let session = run("id", &["-nG"]).unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let db = run("id", &["-nG", &user]).unwrap_or_default();
    match (session.split_whitespace().any(|x| x == g), db.split_whitespace().any(|x| x == g)) {
        (true, _) => State::Ok,
        (false, true) => State::Relogin,
        _ => State::Missing,
    }
}

/// The packages that provide an item. Debian's names differ by release: a shell test picks the one there is.
fn packages(f: Family, item: Item) -> &'static str {
    use Family::*;
    use Item::*;
    match (f, item) {
        (Arch, Qemu) => "qemu-desktop",
        (Arch, Libvirt) => "libvirt dnsmasq virt-manager",
        (Arch, VirtInstall) => "virt-install",
        (Arch, Uefi) => "edk2-ovmf",
        (Arch, Tpm) => "swtpm",
        (Arch, Docker) => "docker",
        (Arch, Compose) => "docker-compose",
        (Arch, Podman) => "podman",
        (Arch, PodmanCompose) => "podman-compose",
        (Debian, Qemu) => "qemu-system-x86",
        (Debian, Libvirt) => "libvirt-daemon-system libvirt-clients dnsmasq-base virt-manager",
        (Debian, VirtInstall) => "virtinst",
        (Debian, Uefi) => "ovmf",
        (Debian, Tpm) => "swtpm swtpm-tools",
        (Debian, Docker) => "docker.io",
        // Ubuntu: docker-compose-v2; Debian 13: docker-compose (v2); Debian 12's docker-compose 1.x isn't the plugin
        (Debian, Compose) => "$(apt-cache show docker-compose-v2 >/dev/null 2>&1 && echo docker-compose-v2 || echo docker-compose)",
        (Debian, Podman) => "podman",
        // (not in Ubuntu 22.04)
        (Debian, PodmanCompose) => "$(apt-cache show podman-compose >/dev/null 2>&1 && echo podman-compose)",
        (Fedora, Qemu) => "qemu-kvm",
        (Fedora, Libvirt) => "libvirt virt-manager",
        (Fedora, VirtInstall) => "virt-install",
        (Fedora, Uefi) => "edk2-ovmf",
        (Fedora, Tpm) => "swtpm swtpm-tools",
        (Fedora, Docker) => "moby-engine",
        (Fedora, Compose) => "docker-compose",
        (Fedora, Podman) => "podman",
        (Fedora, PodmanCompose) => "podman-compose",
        (Suse, Qemu) => "qemu-x86",
        (Suse, Libvirt) => "libvirt virt-manager",
        (Suse, VirtInstall) => "virt-install",
        (Suse, Uefi) => "qemu-ovmf-x86_64",
        (Suse, Tpm) => "swtpm",
        (Suse, Docker) => "docker",
        (Suse, Compose) => "docker-compose",
        (Suse, Podman) => "podman",
        (Suse, PodmanCompose) => "podman-compose",
        _ => "",
    }
}

/// The terminal command that installs what's missing and sets it up (service, group, default network). None: nothing
/// it can do (all there, only a re-login or the BIOS left, or a distro it doesn't know packages for).
pub fn fix_cmd(os_release: &str, checks: &[Check]) -> Option<String> {
    let missing = |i: Item| checks.iter().any(|c| c.item == i && c.state == State::Missing);
    let pkgs: Vec<&str> = checks.iter().filter(|c| c.state == State::Missing).map(|c| c.item).filter_map(|i| {
        let f = family(os_release)?;
        Some(packages(f, i)).filter(|p| !p.is_empty())
    }).collect();
    let needs_pkgs = checks.iter().any(|c| c.state == State::Missing && !matches!(c.item, Item::Kvm | Item::KvmAccess | Item::LibvirtRunning | Item::LibvirtGroup | Item::DefaultNet | Item::DockerRunning | Item::DockerGroup));
    let mut steps = Vec::new();
    if needs_pkgs {
        if pkgs.is_empty() {
            return None; // a distro without a package list here
        }
        let p = pkgs.join(" ");
        steps.push(match family(os_release)? {
            Family::Arch => format!("sudo pacman -Syu --needed {p}"),
            Family::Debian => format!("sudo apt-get update && sudo apt-get install -y {p}"),
            Family::Fedora => format!("sudo dnf install -y {p}"),
            Family::Suse => format!("sudo zypper install -y {p}"),
            Family::Gentoo | Family::Nix => return None,
        });
    }
    if missing(Item::LibvirtRunning) {
        steps.push("sudo systemctl enable --now libvirtd.service".into());
    }
    if missing(Item::LibvirtRunning) || missing(Item::DefaultNet) {
        // (net-start fails when it's already running: fine)
        steps.push("{ sudo virsh -c qemu:///system net-autostart default && sudo virsh -c qemu:///system net-start default; true; }".into());
    }
    if missing(Item::DockerRunning) {
        steps.push("sudo systemctl enable --now docker.service".into());
    }
    let mut groups = Vec::new();
    for (i, g) in [(Item::LibvirtGroup, "libvirt"), (Item::DockerGroup, "docker"), (Item::KvmAccess, "kvm")] {
        if missing(i) {
            steps.push(format!("sudo usermod -aG {g} \"$USER\""));
            groups.push(g);
        }
    }
    if steps.is_empty() {
        return None;
    }
    let mut cmd = steps.join(" && ");
    if !groups.is_empty() {
        cmd += &format!(" && echo && echo 'Added you to the {} group: log out and back in so it applies.'", groups.join(" and "));
    }
    Some(cmd)
}

#[test]
fn fix_cmd_per_distro() {
    let m = |item| Check { item, state: State::Missing };
    let ok = |item| Check { item, state: State::Ok };
    let arch = "ID=cachyos\nID_LIKE=arch\n";
    let c = fix_cmd(arch, &[ok(Item::Kvm), m(Item::Qemu), ok(Item::Libvirt), m(Item::Uefi), m(Item::LibvirtGroup)]).unwrap();
    assert_eq!(c, "sudo pacman -Syu --needed qemu-desktop edk2-ovmf && sudo usermod -aG libvirt \"$USER\" && echo && echo 'Added you to the libvirt group: log out and back in so it applies.'");
    let c = fix_cmd("ID=ubuntu\nID_LIKE=debian\n", &[m(Item::Docker), m(Item::Compose), m(Item::DockerRunning)]).unwrap();
    assert!(c.starts_with("sudo apt-get update && sudo apt-get install -y docker.io $(apt-cache show docker-compose-v2"));
    assert!(std::process::Command::new("bash").args(["-n", "-c", &c]).status().unwrap().success());
    // only the BIOS or a re-login left: nothing to run
    assert_eq!(fix_cmd(arch, &[m(Item::Kvm), Check { item: Item::LibvirtGroup, state: State::Relogin }]), None);
    // an unknown distro: no package list
    assert_eq!(fix_cmd("ID=haiku\n", &[m(Item::Qemu)]), None);
    assert_eq!(family("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n"), Some(Family::Suse));
}

#[test]
#[ignore] // this computer's state: cargo test this_host -- --ignored --nocapture
fn this_host() {
    for k in [Kind::Libvirt, Kind::Docker, Kind::Podman] {
        let c = checks(k, "qemu:///system", false);
        println!("{k:?}: {:?}", c.iter().map(|c| (c.item, c.state)).collect::<Vec<_>>());
        println!("  fix: {:?}", fix_cmd(&std::fs::read_to_string("/etc/os-release").unwrap(), &c));
    }
}
