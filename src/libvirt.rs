//! A new Windows VM in libvirt, installed unattended: what dockur does for containers, with virt-install.
//!
//! The ISOs go into libvirt's "default" storage pool (vol-upload), so QEMU can read them and a remote
//! connection works the same. A small answer-file disc carries autounattend.xml and WinApps' own first-logon
//! script (oem/install.bat: RDP and RemoteApp settings), and the virtio-win disc gives Setup its disk and network
//! drivers and Windows the guest tools (with the QEMU guest agent).

use crate::backend::{home, run, virsh, virtio_iso, xml_escape};
use std::path::{Path, PathBuf};
use std::time::Duration;

const POOL: &str = "default";

/// The Windows versions the installer knows, and what differs between them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Win {
    W11,
    W10,
    W81,
    W7,
}

impl Win {
    pub const ALL: [Win; 4] = [Win::W11, Win::W10, Win::W81, Win::W7];

    pub fn label(self) -> &'static str {
        match self {
            Win::W11 => "Windows 11",
            Win::W10 => "Windows 10",
            Win::W81 => "Windows 8.1",
            Win::W7 => "Windows 7",
        }
    }

    fn osinfo(self) -> &'static str {
        match self {
            Win::W11 => "win11",
            Win::W10 => "win10",
            Win::W81 => "win8.1",
            Win::W7 => "win7",
        }
    }

    /// Microsoft's generic install key for Pro (installs it without activating): WinApps needs Pro's RDP server.
    /// Windows 7 has none: Setup takes the edition the ISO names, or asks.
    pub fn pro_key(self) -> &'static str {
        match self {
            Win::W11 | Win::W10 => "VK7JG-NPHTM-C97JM-9MPGT-3V66T",
            Win::W81 => "XHQ8N-C3MCJ-RQXB6-WCHYG-C9WKB",
            Win::W7 => "",
        }
    }

    /// The virtio-win driver folder Setup loads its disk and network drivers from. Windows 7 gets devices it has
    /// drivers for itself (SATA, e1000): it can't load the SHA-256-only signed virtio drivers without updates.
    fn virtio(self) -> Option<&'static str> {
        match self {
            Win::W11 => Some("w11"),
            Win::W10 => Some("w10"),
            Win::W81 => Some("w8.1"),
            Win::W7 => None,
        }
    }

    /// UEFI (GPT); Windows 7 boots with a BIOS (MBR): it needs a CSM video BIOS that OVMF doesn't have.
    fn uefi(self) -> bool {
        self != Win::W7
    }
}

pub struct NewVm {
    pub uri: String,
    pub name: String,
    pub win: Win,
    /// "" = none (Setup asks, or takes the ISO's edition)
    pub key: String,
    /// a volume already in the pool, or a local file to upload
    pub iso: Iso,
    pub ram_gb: u32,
    pub cores: u32,
    pub disk_gb: u32,
    pub user: String,
    pub pass: String,
}

pub enum Iso {
    Volume(String),
    File(PathBuf),
}

/// The pool's ISO volumes (to pick the Windows installer from).
pub fn pool_isos(uri: &str) -> Vec<String> {
    virsh(uri, &["vol-list", POOL])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|n| n.to_lowercase().ends_with(".iso") && !n.contains("-unattend") && !n.starts_with("virtio-win"))
        .map(String::from)
        .collect()
}

/// A local file as a pool volume (kept: the next VM reuses it). Returns the volume's path.
fn upload(uri: &str, file: &Path, vol: &str, progress: &dyn Fn(&str)) -> Result<String, String> {
    let size = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?.len();
    let existing = virsh(uri, &["vol-info", "--bytes", "--pool", POOL, vol]).ok();
    let same = existing.as_deref().is_some_and(|i| i.lines().any(|l| l.starts_with("Capacity:") && l.contains(&size.to_string())));
    if !same {
        if existing.is_some() {
            virsh(uri, &["vol-delete", "--pool", POOL, vol])?;
        }
        progress(&format!("Copying {} into libvirt's storage", file.file_name().unwrap_or_default().to_string_lossy()));
        virsh(uri, &["vol-create-as", POOL, vol, &size.to_string(), "--format", "raw"])?;
        virsh(uri, &["vol-upload", "--pool", POOL, vol, &file.to_string_lossy()])?;
    }
    Ok(virsh(uri, &["vol-path", "--pool", POOL, vol])?.trim().to_string())
}

/// WinApps' oem folder (install.bat and what it imports), from its installed source.
fn winapps_oem() -> Result<PathBuf, String> {
    [home().join(".local/bin/winapps-src/oem"), "/usr/local/bin/winapps-src/oem".into()]
        .into_iter()
        .find(|p| p.join("install.bat").exists())
        .ok_or_else(|| "WinApps' oem folder (install.bat) wasn't found: is WinApps installed?".into())
}

/// The answer file: Pro on the first disk (UEFI/GPT, Windows 7 BIOS/MBR), a local administrator that signs in once
/// to run WinApps' setup and the guest tools, no online account; Windows 11 without its TPM/Secure Boot/RAM checks.
/// Only settings each version knows: Windows 7's Setup stops at one it doesn't.
pub fn autounattend(win: Win, key: &str, user: &str, pass: &str) -> String {
    let (user, pass) = (xml_escape(user), xml_escape(pass));
    // Setup ignores the letters that don't exist; the discs' letters depend on Windows' order.
    let drivers: String = win.virtio().map_or(String::new(), |folder| {
        let paths = ["D", "E", "F", "G", "H"]
            .iter()
            .enumerate()
            .flat_map(|(i, d)| {
                [("viostor", 2 * i + 1), ("NetKVM", 2 * i + 2)].map(|(drv, key)| {
                    format!(r#"<PathAndCredentials wcm:action="add" wcm:keyValue="{key}"><Path>{d}:\{drv}\{folder}\amd64</Path></PathAndCredentials>"#)
                })
            })
            .collect::<Vec<_>>()
            .join("\n          ");
        format!(
            r#"
    <component name="Microsoft-Windows-PnpCustomizationsWinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <DriverPaths>
          {paths}
      </DriverPaths>
    </component>"#
        )
    });
    let bypass: String = if win == Win::W11 {
        let cmds = ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"]
            .iter()
            .enumerate()
            .map(|(i, v)| {
                format!(
                    r#"<RunSynchronousCommand wcm:action="add"><Order>{}</Order><Path>reg add HKLM\SYSTEM\Setup\LabConfig /v {v} /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>"#,
                    i + 1
                )
            })
            .collect::<Vec<_>>()
            .join("\n        ");
        format!("\n      <RunSynchronous>\n        {cmds}\n      </RunSynchronous>")
    } else {
        String::new()
    };
    let (partitions, windows_part) = if win.uefi() {
        (
            r#"<CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>EFI</Type><Size>300</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>"#,
            3,
        )
    } else {
        (
            r#"<CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter><Active>true</Active></ModifyPartition>
          </ModifyPartitions>"#,
            1,
        )
    };
    let key = if key.trim().is_empty() {
        String::new()
    } else {
        format!("<ProductKey><Key>{}</Key><WillShowUI>OnError</WillShowUI></ProductKey>", xml_escape(key.trim()))
    };
    // Windows 10/11's "no internet" way to a local account
    let nro = if matches!(win, Win::W11 | Win::W10) {
        r#"
    <component name="Microsoft-Windows-Deployment" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add"><Order>1</Order><Path>reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>
      </RunSynchronous>
    </component>"#
    } else {
        ""
    };
    let oobe = if win == Win::W7 {
        "<HideEULAPage>true</HideEULAPage><HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\n        <NetworkLocation>Work</NetworkLocation><ProtectYourPC>3</ProtectYourPC>"
    } else {
        "<HideEULAPage>true</HideEULAPage><HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>\n        <HideOnlineAccountScreens>true</HideOnlineAccountScreens><HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\n        <ProtectYourPC>3</ProtectYourPC>"
    };
    // the guest tools installer is for Windows 10 and later; older ones get just the QEMU guest agent
    let tools = if matches!(win, Win::W11 | Win::W10) {
        r"cmd /c for %i in (D E F G H) do if exist %i:\virtio-win-guest-tools.exe start /wait %i:\virtio-win-guest-tools.exe /install /quiet /norestart"
    } else {
        r"cmd /c for %i in (D E F G H) do if exist %i:\guest-agent\qemu-ga-x86_64.msi msiexec /i %i:\guest-agent\qemu-ga-x86_64.msi /qn /norestart"
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>
      <InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>
    </component>
{drivers}
    <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">{bypass}
      <DiskConfiguration>
        <Disk wcm:action="add">
          <DiskID>0</DiskID><WillWipeDisk>true</WillWipeDisk>
          {partitions}
        </Disk>
      </DiskConfiguration>
      <ImageInstall><OSImage><InstallTo><DiskID>0</DiskID><PartitionID>{windows_part}</PartitionID></InstallTo></OSImage></ImageInstall>
      <UserData><AcceptEula>true</AcceptEula>{key}</UserData>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>*</ComputerName>
    </component>{nro}
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{user}</Name><Group>Administrators</Group>
            <Password><Value>{pass}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled><LogonCount>1</LogonCount><Username>{user}</Username>
        <Password><Value>{pass}</Value><PlainText>true</PlainText></Password>
      </AutoLogon>
      <OOBE>
        {oobe}
      </OOBE>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add"><Order>1</Order><CommandLine>cmd /c for %i in (D E F G H) do if exist %i:\oem\install.bat xcopy /e /i /y %i:\oem C:\OEM</CommandLine><Description>WinApps files</Description></SynchronousCommand>
        <SynchronousCommand wcm:action="add"><Order>2</Order><CommandLine>cmd /c C:\OEM\install.bat &gt; C:\OEM\install.log 2&gt;&amp;1</CommandLine><Description>WinApps setup (RDP, RemoteApp)</Description></SynchronousCommand>
        <SynchronousCommand wcm:action="add"><Order>3</Order><CommandLine>{tools}</CommandLine><Description>virtio drivers and QEMU guest agent</Description></SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"#
    )
}

/// The answer-file disc: autounattend.xml and WinApps' oem folder (without its container-only clock tweak).
fn unattend_iso(v: &NewVm, dir: &Path) -> Result<PathBuf, String> {
    let root = dir.join("disc");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("oem")).map_err(|e| e.to_string())?;
    std::fs::write(root.join("autounattend.xml"), autounattend(v.win, &v.key, &v.user, &v.pass)).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(winapps_oem()?).map_err(|e| e.to_string())?.flatten() {
        if e.file_name() != "Container.reg" && e.path().is_file() {
            std::fs::copy(e.path(), root.join("oem").join(e.file_name())).map_err(|e| e.to_string())?;
        }
    }
    let iso = dir.join(format!("{}-unattend.iso", v.name));
    run("xorriso", &["-as", "mkisofs", "-quiet", "-J", "-R", "-V", "UNATTEND", "-o", &iso.to_string_lossy(), &root.to_string_lossy()])?;
    let _ = std::fs::remove_dir_all(&root);
    Ok(iso)
}

/// Creates and starts the VM; Windows then installs by itself (20–40 minutes, watch it in virt-manager).
pub fn create(v: &NewVm, progress: &dyn Fn(&str)) -> Result<String, String> {
    let uri = v.uri.as_str();
    if virsh(uri, &["dominfo", &v.name]).is_ok() {
        return Err(format!("a VM named {} already exists", v.name));
    }
    let virtio = virtio_iso().ok_or("the virtio-win ISO wasn't found (/usr/share/virtio-win or ~/.cache/winapps-shareframe/dl)")?;
    let dir = home().join(".cache/winapps-gui/libvirt");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    progress("Preparing the answer file");
    let unattend = unattend_iso(v, &dir)?;
    let windows = match &v.iso {
        Iso::Volume(vol) => virsh(uri, &["vol-path", "--pool", POOL, vol])?.trim().to_string(),
        Iso::File(f) => upload(uri, f, &f.file_name().unwrap_or_default().to_string_lossy(), progress)?,
    };
    let virtio = upload(uri, &virtio, &virtio.file_name().unwrap_or_default().to_string_lossy(), progress)?;
    let unattend = upload(uri, &unattend, &format!("{}-unattend.iso", v.name), progress)?;

    progress("Creating the VM");
    let args = install_args(v, &windows, &virtio, &unattend);
    run("virt-install", &args.iter().map(String::as_str).collect::<Vec<_>>())?;

    // UEFI asks to "press any key to boot from CD" for a few seconds; answer it. (A BIOS boots the CD by itself
    // from an empty disk.)
    if v.win.uefi() {
        progress("Starting Windows Setup");
        for _ in 0..12 {
            let _ = virsh(uri, &["send-key", &v.name, "KEY_ENTER"]);
            std::thread::sleep(Duration::from_millis(700));
        }
    }
    Ok(format!("{} is installing Windows (20–40 minutes, it restarts a few times; watch it in virt-manager)", v.name))
}

/// virt-install's arguments for `v`, with the Windows, virtio-win and answer-file discs at these paths.
fn install_args(v: &NewVm, windows: &str, virtio: &str, unattend: &str) -> Vec<String> {
    let (bus, nic) = if v.win.virtio().is_some() { ("virtio", "virtio") } else { ("sata", "e1000") };
    let mut a: Vec<String> = [
        "--connect", &v.uri,
        "--name", &v.name,
        "--osinfo", v.win.osinfo(),
        "--memory", &(v.ram_gb * 1024).to_string(),
        "--vcpus", &v.cores.to_string(),
        "--cpu", "host-passthrough",
    ]
    .map(String::from)
    .into();
    if v.win.uefi() {
        // Secure Boot off (like WinApps' docs): test-signed drivers (Looking Glass IDD, ShareFrame) need it
        a.extend(["--boot", "uefi,firmware.feature0.name=secure-boot,firmware.feature0.enabled=no,firmware.feature1.name=enrolled-keys,firmware.feature1.enabled=no"].map(String::from));
    }
    if v.win == Win::W11 {
        a.extend(["--tpm", "backend.type=emulator,backend.version=2.0,model=tpm-crb"].map(String::from));
    }
    a.extend(
        [
            "--disk".into(), format!("pool={POOL},size={},format=qcow2,bus={bus},discard=unmap", v.disk_gb),
            "--cdrom".into(), windows.into(),
            "--disk".into(), format!("path={virtio},device=cdrom,bus=sata,readonly=on"),
            "--disk".into(), format!("path={unattend},device=cdrom,bus=sata,readonly=on"),
            "--network".into(), format!("network=default,model={nic}"),
        ]
        .into_iter()
        .chain(["--channel", "unix,target.type=virtio,name=org.qemu.guest_agent.0", "--graphics", "spice", "--noautoconsole"].map(String::from)),
    );
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let vm = |win| NewVm { uri: "qemu:///system".into(), name: "t".into(), win, key: win.pro_key().into(), iso: Iso::Volume("w.iso".into()), ram_gb: 4, cores: 2, disk_gb: 64, user: "u".into(), pass: "p".into() };
        let args = |win| install_args(&vm(win), "/w.iso", "/v.iso", "/u.iso").join(" ");
        let a11 = args(Win::W11);
        assert!(a11.contains("--osinfo win11") && a11.contains("--tpm") && a11.contains("uefi") && a11.contains("bus=virtio"));
        let a10 = args(Win::W10);
        assert!(a10.contains("--osinfo win10") && !a10.contains("--tpm") && a10.contains("uefi"));
        let a7 = args(Win::W7);
        assert!(a7.contains("--osinfo win7") && !a7.contains("uefi") && a7.contains("bus=sata,discard") && a7.contains("model=e1000"));

        let x7 = autounattend(Win::W7, "", "u", "p");
        assert!(!x7.contains("ProductKey") && !x7.contains("DriverPaths") && !x7.contains("HideOnlineAccountScreens") && !x7.contains("LabConfig") && !x7.contains("BypassNRO"));
        assert!(x7.contains("<Active>true</Active>") && x7.contains("<PartitionID>1</PartitionID></InstallTo>") && x7.contains("qemu-ga-x86_64.msi"));
        let x81 = autounattend(Win::W81, Win::W81.pro_key(), "u", "p");
        assert!(x81.contains(r"E:\viostor\w8.1\amd64") && x81.contains("XHQ8N") && !x81.contains("BypassNRO") && x81.contains("HideOnlineAccountScreens"));
        let x10 = autounattend(Win::W10, Win::W10.pro_key(), "u", "p");
        assert!(x10.contains("BypassNRO") && !x10.contains("LabConfig") && x10.contains("<Type>EFI</Type>"));
        // well-formed for every version (a parse error stops Setup)
        for w in Win::ALL {
            let x = autounattend(w, w.pro_key(), "u", "p");
            assert_eq!(x.matches("<component ").count(), x.matches("</component>").count(), "{w:?}");
            assert_eq!(x.matches("<settings ").count(), x.matches("</settings>").count(), "{w:?}");
        }
    }

    #[test]
    fn answer_file_escapes_and_lists_drivers() {
        let x = autounattend(Win::W11, Win::W11.pro_key(), "Ann & Co", "p<w>\"d'");
        assert!(x.contains("<Name>Ann &amp; Co</Name>"));
        assert!(x.contains("<Value>p&lt;w>&quot;d&apos;</Value>"));
        assert!(x.contains(r"E:\viostor\w11\amd64") && x.contains(r"H:\NetKVM\w11\amd64"));
        // every driver path has its own key
        let keys: std::collections::HashSet<_> = x.match_indices("wcm:keyValue=\"").map(|(i, _)| &x[i..i + 16]).collect();
        assert_eq!(keys.len(), 10);
    }
}
