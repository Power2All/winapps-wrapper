// WinApps tray bridge, Windows side.
//
// Keeps a table of the notification-area ("tray") icons, read by hooking the
// taskbar's Shell_TrayWnd (trayhook.dll copies every Shell_NotifyIcon call to
// this program; the taskbar still handles it), and serves it to the Linux side
// (winapps-tray) over TCP, which shows them in the Linux tray and sends clicks
// back. Works the same under Looking Glass and RDP: it only needs the VM's
// network.
//
// Protocol, UTF-8 lines:
//   Linux -> Windows: AUTH <token>   (first line; anything else closes)
//                     CLICK <id> <left|right|middle|double> <x> <y>
//   Windows -> Linux: ICON <id> <title> <tooltip> <w> <h> <argb>
//                       (title, tooltip and argb are base64; argb is w*h
//                        pixels, 4 bytes each in A,R,G,B order)
//                     DEL <id>
//
// Usage: traybridge.exe [port]   (default 47800; the token is read from
//        token.txt next to this program)
#include <winsock2.h>
#include <windows.h>
#include <shellapi.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WM_SOCKET   (WM_APP + 1)
#define TIMER_CHECK 1
#define MAX_ICONS   128
#define MAX_LINE    512

#pragma pack(push, 4)
// What Shell_NotifyIcon sends Shell_TrayWnd (WM_COPYDATA, dwData 1): handles
// as 32 bits, so 32- and 64-bit callers look the same. Newer Windows appends
// more after hBalloonIcon; only this prefix is read.
typedef struct
{
  DWORD cbSize, hWnd, uID, uFlags, uCallbackMessage, hIcon;
  WCHAR szTip[128];
  DWORD dwState, dwStateMask;
  WCHAR szInfo[256];
  UINT  uVersion;
  WCHAR szInfoTitle[64];
  DWORD dwInfoFlags;
  GUID  guidItem;
  DWORD hBalloonIcon;
}
NID32;
typedef struct
{
  DWORD signature;  // 0x34753423
  DWORD message;    // NIM_*
  NID32 nid;
}
TrayData;
#pragma pack(pop)

typedef struct
{
  BOOL   used;
  HWND   hwnd;
  UINT   uid;
  GUID   guid;      // zero: identified by hwnd + uid
  UINT   callback;  // 0: no NIF_MESSAGE (nothing to click)
  UINT   version;
  DWORD  state;
  WCHAR  tip[128];
  char   title[128];
  int    w, h;
  BYTE * argb;
  BOOL   shown;     // the Linux side has it
}
Icon;

static Icon    g_icons[MAX_ICONS];
static HWND    g_window;
static HWND    g_tray;
static HHOOK   g_hook;
static HMODULE g_hookDll;
static SOCKET  g_listen = INVALID_SOCKET;
static SOCKET  g_client = INVALID_SOCKET;
static BOOL    g_authed;
static char    g_token[128];
static char    g_in[MAX_LINE];
static size_t  g_inLen;

// ---------------------------------------------------------------- utilities

static void Base64(const BYTE * data, size_t len, char * out)
{
  static const char t[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  size_t o = 0;
  for (size_t i = 0; i < len; i += 3)
  {
    const unsigned v = data[i] << 16 |
      (i + 1 < len ? data[i + 1] << 8 : 0) | (i + 2 < len ? data[i + 2] : 0);
    out[o++] = t[v >> 18 & 63];
    out[o++] = t[v >> 12 & 63];
    out[o++] = i + 1 < len ? t[v >> 6 & 63] : '=';
    out[o++] = i + 2 < len ? t[v      & 63] : '=';
  }
  out[o] = 0;
}

static void SendAll(const char * data, size_t len)
{
  if (g_client == INVALID_SOCKET || !g_authed)
    return;
  // Blocking for the write: lines are small and the peer is the host.
  u_long blocking = 0;
  WSAAsyncSelect(g_client, g_window, 0, 0);
  ioctlsocket(g_client, FIONBIO, &blocking);
  while (len)
  {
    const int n = send(g_client, data, (int)min(len, (size_t)1 << 20), 0);
    if (n <= 0)
      break;
    data += n;
    len  -= n;
  }
  WSAAsyncSelect(g_client, g_window, WM_SOCKET, FD_READ | FD_CLOSE);
}

static BOOL IsZeroGuid(const GUID * g)
{
  static const GUID zero;
  return !memcmp(g, &zero, sizeof(zero));
}

static void IconId(const Icon * icon, char * id)
{
  if (!IsZeroGuid(&icon->guid))
    sprintf(id, "g%08lx%04x%04x%02x%02x%02x%02x%02x%02x%02x%02x",
      icon->guid.Data1, icon->guid.Data2, icon->guid.Data3,
      icon->guid.Data4[0], icon->guid.Data4[1], icon->guid.Data4[2],
      icon->guid.Data4[3], icon->guid.Data4[4], icon->guid.Data4[5],
      icon->guid.Data4[6], icon->guid.Data4[7]);
  else
    sprintf(id, "h%llx-%x", (unsigned long long)(ULONG_PTR)icon->hwnd,
      icon->uid);
}

static void ProcessExe(HWND hwnd, WCHAR * exe)
{
  DWORD pid = 0;
  exe[0] = 0;
  GetWindowThreadProcessId(hwnd, &pid);
  HANDLE p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
  if (p)
  {
    DWORD n = MAX_PATH;
    QueryFullProcessImageNameW(p, 0, exe, &n);
    CloseHandle(p);
  }
}

// The app's name for the Linux tray: its FileDescription, else the exe name.
static void AppTitle(const WCHAR * exe, char * title, size_t size)
{
  WCHAR name[260] = L"";
  DWORD handle, len = GetFileVersionInfoSizeW(exe, &handle);
  void * info = len ? malloc(len) : NULL;
  if (info && GetFileVersionInfoW(exe, 0, len, info))
  {
    struct { WORD lang, page; } * tr;
    UINT trLen, valueLen;
    WCHAR key[64], * value;
    if (VerQueryValueW(info, L"\\VarFileInfo\\Translation", (void **)&tr,
          &trLen) && trLen >= sizeof(*tr))
    {
      swprintf(key, 64, L"\\StringFileInfo\\%04x%04x\\FileDescription",
        tr->lang, tr->page);
      if (VerQueryValueW(info, key, (void **)&value, &valueLen) && valueLen)
        lstrcpynW(name, value, 260);
    }
  }
  free(info);
  if (!name[0])
  {
    const WCHAR * base = wcsrchr(exe, L'\\');
    lstrcpynW(name, base ? base + 1 : exe, 260);
    WCHAR * dot = wcsrchr(name, L'.');
    if (dot)
      *dot = 0;
  }
  WideCharToMultiByte(CP_UTF8, 0, name, -1, title, (int)size, NULL, NULL);
}

// The icon's pixels, A,R,G,B bytes, at its best resource size up to 64 px
// (the tray hands over a small 16 px icon; the Linux tray scales).
static BOOL IconPixels(HICON src, int * w, int * h, BYTE ** argb)
{
  HICON icon = NULL;
  static const int sizes[] = { 64, 48, 32 };
  for (int i = 0; i < 3 && !icon; ++i)
    icon = CopyImage(src, IMAGE_ICON, sizes[i], sizes[i],
      LR_COPYFROMRESOURCE);
  if (!icon)
    icon = CopyIcon(src);
  if (!icon)
    return FALSE;

  ICONINFO info;
  BOOL ok = FALSE;
  if (GetIconInfo(icon, &info))
  {
    BITMAP bm;
    HBITMAP color = info.hbmColor;
    if (color && GetObjectW(color, sizeof(bm), &bm) &&
        bm.bmWidth > 0 && bm.bmWidth <= 256 &&
        bm.bmHeight > 0 && bm.bmHeight <= 256)
    {
      const int W = bm.bmWidth, H = bm.bmHeight;
      BITMAPINFO bi = { .bmiHeader = { .biSize = sizeof(BITMAPINFOHEADER),
        .biWidth = W, .biHeight = -H, .biPlanes = 1, .biBitCount = 32,
        .biCompression = BI_RGB } };
      BYTE * bgra = malloc((size_t)W * H * 4);
      BYTE * mask = malloc((size_t)W * H * 4);
      HDC dc = GetDC(NULL);
      if (bgra && mask &&
          GetDIBits(dc, color, 0, H, bgra, &bi, DIB_RGB_COLORS))
      {
        BOOL alpha = FALSE;
        for (int i = 0; i < W * H; ++i)
          alpha |= bgra[i * 4 + 3] != 0;
        // No alpha channel: the AND mask says what is transparent.
        const BOOL haveMask = !alpha && info.hbmMask &&
          GetDIBits(dc, info.hbmMask, 0, H, mask, &bi, DIB_RGB_COLORS);
        *argb = malloc((size_t)W * H * 4);
        if (*argb)
        {
          for (int i = 0; i < W * H; ++i)
          {
            const BYTE a = alpha ? bgra[i * 4 + 3] :
              haveMask && mask[i * 4] ? 0 : 255;
            (*argb)[i * 4 + 0] = a;
            (*argb)[i * 4 + 1] = bgra[i * 4 + 2];
            (*argb)[i * 4 + 2] = bgra[i * 4 + 1];
            (*argb)[i * 4 + 3] = bgra[i * 4 + 0];
          }
          *w = W;
          *h = H;
          ok = TRUE;
        }
      }
      ReleaseDC(NULL, dc);
      free(bgra);
      free(mask);
    }
    if (info.hbmColor) DeleteObject(info.hbmColor);
    if (info.hbmMask)  DeleteObject(info.hbmMask);
  }
  DestroyIcon(icon);
  return ok;
}

// ------------------------------------------------------------ icon table

static void SendIcon(Icon * icon)
{
  char id[64];
  IconId(icon, id);
  if (!icon->argb || (icon->state & NIS_HIDDEN))
  {
    if (icon->shown)
    {
      char line[96];
      sprintf(line, "DEL %s\n", id);
      SendAll(line, strlen(line));
      icon->shown = FALSE;
    }
    return;
  }

  char tip[512];
  WideCharToMultiByte(CP_UTF8, 0, icon->tip, -1, tip, sizeof(tip), NULL, NULL);
  const size_t pixels = (size_t)icon->w * icon->h * 4;
  char * line = malloc(256 + 2 * sizeof(icon->title) + 2 * sizeof(tip) +
    2 * pixels);
  if (!line)
    return;
  char * p = line + sprintf(line, "ICON %s ", id);
  Base64((const BYTE *)icon->title, strlen(icon->title), p); p += strlen(p);
  *p++ = ' ';
  Base64((const BYTE *)tip, strlen(tip), p);                 p += strlen(p);
  p += sprintf(p, " %d %d ", icon->w, icon->h);
  Base64(icon->argb, pixels, p);                             p += strlen(p);
  *p++ = '\n';
  SendAll(line, p - line);
  free(line);
  icon->shown = g_authed;
}

static void RemoveIcon(Icon * icon)
{
  icon->state |= NIS_HIDDEN;
  SendIcon(icon);
  free(icon->argb);
  memset(icon, 0, sizeof(*icon));
}

static Icon * FindIcon(HWND hwnd, UINT uid, const GUID * guid)
{
  for (int i = 0; i < MAX_ICONS; ++i)
  {
    Icon * icon = &g_icons[i];
    if (icon->used && (guid ? !memcmp(&icon->guid, guid, sizeof(*guid)) :
          icon->hwnd == hwnd && icon->uid == uid))
      return icon;
  }
  return NULL;
}

static void OnTrayData(const TrayData * data)
{
  const NID32 * nid  = &data->nid;
  const HWND    hwnd = (HWND)(LONG_PTR)(LONG)nid->hWnd;
  const GUID  * guid = (nid->uFlags & NIF_GUID) &&
    !IsZeroGuid(&nid->guidItem) ? &nid->guidItem : NULL;
  Icon * icon = FindIcon(hwnd, nid->uID, guid);

  switch (data->message)
  {
    case NIM_DELETE:
      if (icon)
        RemoveIcon(icon);
      return;

    case NIM_SETVERSION:
      if (icon)
        icon->version = nid->uVersion;
      return;

    case NIM_ADD:
    case NIM_MODIFY:
      break;

    default:
      return;
  }

  // An update for an icon we don't know is new to us: we may have missed its
  // NIM_ADD (apps that answer TaskbarCreated with NIM_MODIFY first, as the
  // taskbar already has their icon).
  if (!icon)
  {
    // The taskbar's own icons (volume, network, ...) are Linux's business.
    WCHAR exe[MAX_PATH];
    ProcessExe(hwnd, exe);
    const WCHAR * base = wcsrchr(exe, L'\\');
    if (base && !_wcsicmp(base + 1, L"explorer.exe"))
      return;
    for (int i = 0; i < MAX_ICONS && !icon; ++i)
      if (!g_icons[i].used)
        icon = &g_icons[i];
    if (!icon)
      return;
    icon->used = TRUE;
    icon->hwnd = hwnd;
    icon->uid  = nid->uID;
    if (guid)
      icon->guid = *guid;
    AppTitle(exe, icon->title, sizeof(icon->title));
  }

  if (nid->uFlags & NIF_MESSAGE)
    icon->callback = nid->uCallbackMessage;
  if (nid->uFlags & NIF_TIP)
    lstrcpynW(icon->tip, nid->szTip, 128);
  if (nid->uFlags & NIF_STATE)
    icon->state = (icon->state & ~nid->dwStateMask) |
      (nid->dwState & nid->dwStateMask);
  if ((nid->uFlags & NIF_ICON) && nid->hIcon)
  {
    BYTE * argb = NULL;
    int w, h;
    if (IconPixels((HICON)(LONG_PTR)(LONG)nid->hIcon, &w, &h, &argb))
    {
      free(icon->argb);
      icon->argb = argb;
      icon->w    = w;
      icon->h    = h;
    }
  }
  SendIcon(icon);
}

// Icons of apps that died without NIM_DELETE.
static void DropDeadIcons(void)
{
  for (int i = 0; i < MAX_ICONS; ++i)
    if (g_icons[i].used && !IsWindow(g_icons[i].hwnd))
      RemoveIcon(&g_icons[i]);
}

// ------------------------------------------------------------- clicks

// Does what the taskbar does for a click on the icon: the app gets its
// callback message, and may take the foreground (for its menu).
static void Click(const char * id, const char * button, int x, int y)
{
  Icon * icon = NULL;
  for (int i = 0; i < MAX_ICONS && !icon; ++i)
  {
    char other[64];
    if (!g_icons[i].used)
      continue;
    IconId(&g_icons[i], other);
    if (!strcmp(other, id))
      icon = &g_icons[i];
  }
  if (!icon || !icon->callback || !IsWindow(icon->hwnd))
    return;

  const BOOL v4 = icon->version >= 4;
  UINT msgs[3] = { 0 };
  if (!strcmp(button, "left"))
  {
    msgs[0] = WM_LBUTTONDOWN; msgs[1] = WM_LBUTTONUP;
    msgs[2] = v4 ? NIN_SELECT : 0;
  }
  else if (!strcmp(button, "double"))
  {
    msgs[0] = WM_LBUTTONDBLCLK; msgs[1] = WM_LBUTTONUP;
  }
  else if (!strcmp(button, "right"))
  {
    msgs[0] = WM_RBUTTONDOWN; msgs[1] = WM_RBUTTONUP;
    msgs[2] = v4 ? WM_CONTEXTMENU : 0;
  }
  else if (!strcmp(button, "middle"))
  {
    msgs[0] = WM_MBUTTONDOWN; msgs[1] = WM_MBUTTONUP;
  }
  else
    return;

  // Menus open at the pointer: put it where the click was.
  SetCursorPos(x, y);

  // The foreground lock: borrow the foreground thread's input state so the
  // app may raise its window or menu, as the taskbar lets it.
  DWORD pid = 0;
  GetWindowThreadProcessId(icon->hwnd, &pid);
  const DWORD fg   = GetWindowThreadProcessId(GetForegroundWindow(), NULL);
  const DWORD self = GetCurrentThreadId();
  const BOOL attached = fg && fg != self && AttachThreadInput(self, fg, TRUE);
  AllowSetForegroundWindow(pid);
  if (attached)
    AttachThreadInput(self, fg, FALSE);

  for (int i = 0; i < 3 && msgs[i]; ++i)
    PostMessageW(icon->hwnd, icon->callback,
      v4 ? MAKEWPARAM((SHORT)x, (SHORT)y) : (WPARAM)icon->uid,
      v4 ? MAKELPARAM(msgs[i], icon->uid) : (LPARAM)msgs[i]);
}

// ------------------------------------------------------------ network

static void CloseClient(void)
{
  if (g_client != INVALID_SOCKET)
    closesocket(g_client);
  g_client = INVALID_SOCKET;
  g_authed = FALSE;
  g_inLen  = 0;
  for (int i = 0; i < MAX_ICONS; ++i)
    g_icons[i].shown = FALSE;
}

static void OnLine(const char * line)
{
  if (!g_authed)
  {
    // Constant-time compare; a wrong token ends the connection.
    const size_t n = strlen(g_token);
    unsigned diff = strncmp(line, "AUTH ", 5) || strlen(line + 5) != n;
    for (size_t i = 0; !diff && i < n; ++i)
      diff |= (unsigned char)line[5 + i] ^ (unsigned char)g_token[i];
    if (diff)
    {
      CloseClient();
      return;
    }
    g_authed = TRUE;
    for (int i = 0; i < MAX_ICONS; ++i)
      if (g_icons[i].used)
        SendIcon(&g_icons[i]);
    return;
  }

  char id[64], button[16];
  int x, y;
  if (sscanf(line, "CLICK %63s %15s %d %d", id, button, &x, &y) == 4)
    Click(id, button, x, y);
}

static void OnSocket(WPARAM wParam, LPARAM lParam)
{
  const SOCKET s = (SOCKET)wParam;
  switch (WSAGETSELECTEVENT(lParam))
  {
    case FD_ACCEPT:
    {
      const SOCKET c = accept(g_listen, NULL, NULL);
      if (c == INVALID_SOCKET)
        return;
      CloseClient();  // one Linux side at a time: the newest
      g_client = c;
      WSAAsyncSelect(g_client, g_window, WM_SOCKET, FD_READ | FD_CLOSE);
      return;
    }

    case FD_READ:
    {
      if (s != g_client)
        return;
      const int n = recv(s, g_in + g_inLen,
        (int)(sizeof(g_in) - 1 - g_inLen), 0);
      if (n <= 0)
      {
        if (WSAGetLastError() != WSAEWOULDBLOCK)
          CloseClient();
        return;
      }
      g_inLen += n;
      g_in[g_inLen] = 0;
      char * start = g_in, * nl;
      while (g_client != INVALID_SOCKET && (nl = strchr(start, '\n')))
      {
        *nl = 0;
        if (nl > start && nl[-1] == '\r')
          nl[-1] = 0;
        OnLine(start);
        start = nl + 1;
      }
      if (g_client == INVALID_SOCKET)
        return;
      g_inLen -= start - g_in;
      memmove(g_in, start, g_inLen);
      if (g_inLen >= sizeof(g_in) - 1)
        CloseClient();  // a line that long is no line of ours
      return;
    }

    case FD_CLOSE:
      if (s == g_client)
        CloseClient();
      return;
  }
}

// ------------------------------------------------------------- the hook

// (Re)hooks the taskbar: at start, and when Explorer (or RDP's shell)
// restarts. Then every app re-adds its icons, as after an Explorer restart.
static void HookTray(void)
{
  const HWND tray = FindWindowW(L"Shell_TrayWnd", NULL);
  if (tray == g_tray && (g_hook || !tray))
    return;

  if (g_hook)
    UnhookWindowsHookEx(g_hook);
  g_hook = NULL;
  g_tray = tray;
  if (!tray)
    return;

  HOOKPROC proc;
  FARPROC  addr = GetProcAddress(g_hookDll, "TrayHookProc");
  memcpy(&proc, &addr, sizeof(proc));
  g_hook = proc ? SetWindowsHookExW(WH_CALLWNDPROC, proc, g_hookDll,
    GetWindowThreadProcessId(tray, NULL)) : NULL;
  if (g_hook)
    SendNotifyMessageW(HWND_BROADCAST,
      RegisterWindowMessageW(L"TaskbarCreated"), 0, 0);
}

static LRESULT CALLBACK WndProc(HWND hwnd, UINT msg, WPARAM wParam,
  LPARAM lParam)
{
  switch (msg)
  {
    case WM_COPYDATA:
    {
      const COPYDATASTRUCT * cds = (const COPYDATASTRUCT *)lParam;
      if (cds->lpData && cds->cbData >= sizeof(TrayData) &&
          ((const TrayData *)cds->lpData)->signature == 0x34753423)
        OnTrayData((const TrayData *)cds->lpData);
      return TRUE;
    }

    case WM_SOCKET:
      OnSocket(wParam, lParam);
      return 0;

    case WM_TIMER:
      HookTray();
      DropDeadIcons();
      return 0;
  }
  return DefWindowProcW(hwnd, msg, wParam, lParam);
}

int WINAPI wWinMain(HINSTANCE inst, HINSTANCE prev, LPWSTR cmd, int show)
{
  (void)prev; (void)show;

  // One bridge per session.
  CreateMutexW(NULL, FALSE, L"Local\\WinAppsTrayBridge");
  if (GetLastError() == ERROR_ALREADY_EXISTS)
    return 0;

  WCHAR dir[MAX_PATH], path[MAX_PATH];
  GetModuleFileNameW(NULL, dir, MAX_PATH);
  *wcsrchr(dir, L'\\') = 0;
  swprintf(path, MAX_PATH, L"%ls\\token.txt", dir);
  FILE * f = _wfopen(path, L"rb");
  if (!f)
    return 1;
  const size_t n = fread(g_token, 1, sizeof(g_token) - 1, f);
  fclose(f);
  g_token[n] = 0;
  g_token[strcspn(g_token, "\r\n")] = 0;
  if (strlen(g_token) < 16)
    return 1;

  swprintf(path, MAX_PATH, L"%ls\\trayhook.dll", dir);
  g_hookDll = LoadLibraryW(path);
  if (!g_hookDll)
    return 1;

  WNDCLASSW wc = { .lpfnWndProc = WndProc, .hInstance = inst,
    .lpszClassName = L"WinAppsTrayBridge" };
  RegisterClassW(&wc);
  g_window = CreateWindowExW(0, wc.lpszClassName, L"", 0, 0, 0, 0, 0,
    HWND_MESSAGE, NULL, inst, NULL);
  ChangeWindowMessageFilterEx(g_window, WM_COPYDATA, MSGFLT_ALLOW, NULL);

  WSADATA wsa;
  if (WSAStartup(MAKEWORD(2, 2), &wsa))
    return 1;
  g_listen = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
  struct sockaddr_in addr = { .sin_family = AF_INET,
    .sin_port = htons(cmd && *cmd ? (u_short)_wtoi(cmd) : 47800) };
  if (g_listen == INVALID_SOCKET ||
      bind(g_listen, (struct sockaddr *)&addr, sizeof(addr)) ||
      listen(g_listen, 2))
    return 1;
  WSAAsyncSelect(g_listen, g_window, WM_SOCKET, FD_ACCEPT);

  HookTray();
  SetTimer(g_window, TIMER_CHECK, 2000, NULL);

  MSG msg;
  while (GetMessageW(&msg, NULL, 0, 0) > 0)
    DispatchMessageW(&msg);
  if (g_hook)
    UnhookWindowsHookEx(g_hook);
  return 0;
}
