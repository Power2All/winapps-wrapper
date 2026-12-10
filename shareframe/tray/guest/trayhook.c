// Loaded into Explorer by traybridge.exe (SetWindowsHookEx on the taskbar's
// thread): copies every Shell_NotifyIcon call that reaches Shell_TrayWnd
// (WM_COPYDATA, dwData 1) to traybridge's window. Explorer still handles it.
#include <windows.h>

LRESULT CALLBACK TrayHookProc(int code, WPARAM wParam, LPARAM lParam)
{
  const CWPSTRUCT * m = (const CWPSTRUCT *)lParam;
  if (code == HC_ACTION && m->message == WM_COPYDATA)
  {
    const COPYDATASTRUCT * cds = (const COPYDATASTRUCT *)m->lParam;
    WCHAR cls[32];
    if (cds && cds->dwData == 1 &&
        GetClassNameW(m->hwnd, cls, 32) && !lstrcmpW(cls, L"Shell_TrayWnd"))
    {
      HWND bridge = FindWindowExW(HWND_MESSAGE, NULL, L"WinAppsTrayBridge", NULL);
      DWORD_PTR result;
      if (bridge)
        SendMessageTimeoutW(bridge, WM_COPYDATA, (WPARAM)m->hwnd, (LPARAM)cds,
          SMTO_ABORTIFHUNG | SMTO_BLOCK, 100, &result);
    }
  }
  return CallNextHookEx(NULL, code, wParam, lParam);
}
