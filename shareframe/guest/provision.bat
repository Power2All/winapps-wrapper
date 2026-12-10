@echo off
rem Installs what WinApps' Looking Glass mode needs in Windows. setup-vm.sh copies this next to the files it uses and
rem runs it once as the WinApps user (an administrator): provision.bat <that user's password>
rem   - virtio-serial driver + QEMU guest agent: the host starts programs in Windows without RDP
rem   - IVSHMEM driver + Looking Glass host (service): the screen goes to the host through shared memory
rem   - task "WinAppsLaunch": runs C:\ProgramData\WinApps\launch.cmd in the signed-in user's session
rem   - automatic sign-in: Looking Glass shows the console session, so someone has to be signed in there
pushd "%~dp0" || exit /b 1

rem The IVSHMEM driver is signed by Red Hat but not WHQL: trust its publisher first, or pnputil asks.
powershell -NoProfile -Command "$c=(Get-AuthenticodeSignature ivshmem\ivshmem.cat).SignerCertificate; $p=\"$env:TEMP\redhat.cer\"; Export-Certificate -Cert $c -FilePath $p | Out-Null; certutil -addstore -f TrustedPublisher $p | Out-Null"
pnputil /add-driver vioserial\vioser.inf /install
pnputil /add-driver ivshmem\ivshmem.inf /install
msiexec /i qemu-ga-x86_64.msi /qn /norestart
looking-glass-host-setup.exe /S

rem Looking Glass needs the display on: when Windows powers it off, the IDD loses its swap chain and the client shows
rem only an hourglass. Never turn off the display, sleep or hibernate.
powercfg /change monitor-timeout-ac 0
powercfg /change monitor-timeout-dc 0
powercfg /change standby-timeout-ac 0
powercfg /change standby-timeout-dc 0
powercfg /change hibernate-timeout-ac 0

rem Windows 11 opens consoles in Windows Terminal, which ignores -WindowStyle Hidden, and Looking Glass shows the
rem console session: the launch files below and WinApps' TimeSync task would each leave a window open. conhost
rem --headless runs them without one (programs they start get their own windows as usual).
mkdir C:\ProgramData\WinApps 2>nul
type nul > C:\ProgramData\WinApps\launch.cmd
schtasks /create /tn WinAppsLaunch /tr "conhost.exe --headless cmd.exe /c C:\ProgramData\WinApps\launch.cmd" /sc once /st 00:00 /it /rl highest /ru "%USERNAME%" /f
rem Per-app mode: one task and one launch file per app monitor (1-3), so launches can't overwrite each other.
copy /y launch-app.ps1 C:\ProgramData\WinApps\ >nul
for %%n in (1 2 3) do (
  type nul > C:\ProgramData\WinApps\launch-%%n.cmd
  schtasks /create /tn WinAppsLaunch%%n /tr "conhost.exe --headless cmd.exe /c C:\ProgramData\WinApps\launch-%%n.cmd" /sc once /st 00:00 /it /rl highest /ru "%USERNAME%" /f
)
powershell -NoProfile -Command "$t=Get-ScheduledTask TimeSync -EA 0; if ($t -and $t.Actions[0].Execute -ne 'conhost.exe') { $a=$t.Actions[0]; Set-ScheduledTask -TaskName TimeSync -Action (New-ScheduledTaskAction -Execute conhost.exe -Argument ('--headless '+$a.Execute+' '+$a.Arguments)) | Out-Null }"

set WL=HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon
reg add "%WL%" /v AutoAdminLogon /t REG_SZ /d 1 /f >nul
reg add "%WL%" /v DefaultUserName /t REG_SZ /d "%USERNAME%" /f >nul
reg add "%WL%" /v DefaultPassword /t REG_SZ /d "%~1" /f >nul
rem The unattended install's one-time logon counter would wipe the three values above at the next boot, and Windows
rem 11's "passwordless" sign-in (DevicePasswordLessBuildVersion 2) blocks automatic sign-in.
reg delete "%WL%" /v AutoLogonCount /f >nul 2>&1
reg add "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\PasswordLess\Device" /v DevicePasswordLessBuildVersion /t REG_DWORD /d 0 /f >nul

rem Taskbar on the main display only: per-app monitors show just their app (runs as the user, so HKCU is theirs).
reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v MMTaskbarEnabled /t REG_DWORD /d 0 /f >nul

echo done> provision.done
popd
rem Shut down so the host can start the VM with its new devices (a restart from inside Windows doesn't apply them).
shutdown /s /t 5 /f
