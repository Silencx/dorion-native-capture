# Native capture for Dorion

Game streams in [Dorion](https://github.com/SpikeHD/Dorion) can drop to 0-10 fps as soon as the
game is in front, because WebView2's own screen capture stalls
([WebView2 #4176](https://github.com/MicrosoftEdge/WebView2Feedback/issues/4176),
[Dorion #153](https://github.com/SpikeHD/Dorion/issues/153)). This shelter plugin replaces that
capture with a small helper program that uses Windows Graphics Capture.

- Keeps streaming while the game is in front
- Windows and whole screens in their own tabs, with previews
- HDR screens and HDR games keep normal colors for viewers
- Resolution and frame rate choice, limited to what Discord allows your account
- Stream audio from the shared app only, or everything except Dorion for a whole screen

Windows 10 (2004 or newer) or Windows 11, 64-bit.

## Install

1. In Dorion, open **Settings > Shelter > Plugins > Add Plugin**, paste this link and add it:

   ```
   https://raw.githubusercontent.com/Silencx/dorion-native-capture/HEAD/shelter/
   ```

2. Switch the plugin on and click **Download** on the card that appears. Your browser downloads
   `dorion-capture.exe`.
3. Open the downloaded file once. The card in Dorion then closes by itself.

From then on **Go Live** starts the helper when needed, and it exits about a minute after Dorion is
closed. If Dorion asks to open dorion-capture, allow it.

The exe isn't signed, so Windows may warn about an unknown app. You can
[build it yourself](#build) instead.

While it runs, the helper has an icon next to the clock (maybe behind the **^** arrow). Click it to
open the exe's folder or to close the helper; Go Live starts it again. To move or rename the exe,
close it there first, then open it once more.

### Without shelter

`dorion-capture.exe` also contains the same plugin as a regular Dorion plugin. Open the exe while
the shelter plugin isn't installed, then restart Dorion. Don't use both.

## Update

Shelter updates the plugin when Dorion starts. The exe isn't updated automatically. When there is
a new one, the plugin's list says so: click **Download** there and open the new exe. It replaces the
old one, which you can then delete.

## Uninstall

In the plugin's settings (the gear icon), click **Uninstall**. Then delete the exe in the folder
that opens, and delete the plugin in shelter.

## What it changes on your PC

- One link type for your Windows user, `dorion-capture:`
  (`HKCU\Software\Classes\dorion-capture`), which the plugin opens to start the helper
- Without shelter: `native-capture.js` in `%USERPROFILE%\dorion\plugins`

Nothing in Dorion's own files is changed, and nothing starts with Windows.

## How it works

The helper captures the chosen window or screen, scales it and converts it to NV12 on the GPU, and
sends the frames to the plugin over a WebSocket on `127.0.0.1:47823`. The plugin hands them to
Discord as a normal screen share; Discord does the encoding and sending as usual.

- Only pages from discord.com can connect to the helper, and only windows and screens from its own
  list can be captured.
- The helper itself makes no internet connections.
- The exe is only downloaded when you click Download, from this repository.

## Good to know

- If a game uses the whole GPU, the capture gets fewer frames too. Capping the game a little below
  its usual frame rate helps.
- The sound of games that run as administrator may not be available; the picture still works.
- Like other Discord client mods, this isn't supported by Discord.

## Build

Needs [Rust](https://rustup.rs) (MSVC) and Node.js.

```
node plugin/build-shelter.mjs <owner>/<repo>
```

This builds the helper and writes `plugin.js`, `plugin.json` and `dorion-capture.exe` to `shelter/`.
