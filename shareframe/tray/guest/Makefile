# Windows side of the tray bridge, cross-built with MinGW-w64.
CC      = x86_64-w64-mingw32-gcc
CFLAGS  = -O2 -Wall -Wextra

all: traybridge.exe trayhook.dll

traybridge.exe: traybridge.c
	$(CC) $(CFLAGS) -municode -mwindows -o $@ $< -lws2_32 -lversion

trayhook.dll: trayhook.c
	$(CC) $(CFLAGS) -shared -o $@ $<

clean:
	rm -f traybridge.exe trayhook.dll
