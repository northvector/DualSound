<p align="center"><img src="assets/icon.png" width="96" alt="DualSound icon"></p>

# DualSound

Use your DualSense / DualShock 4 speaker and headset jack wirelessly, without the official
dongle. DualSound (the *DualSense Audio* app) streams Windows audio over Bluetooth to the
controller speaker or headset jack, from a small terminal UI that lives in the tray.

Made by **Northvector**.

## Features

- **Audio out over Bluetooth** — WASAPI loopback of any Windows playback device, Opus
  (2 × 200-byte CBR frames per `0x39` report, 21.333 ms pacing, 512→480 "ClockFix").
- **DualShock 4 support** (v1 `0x05C4`, v2 `0x09CC`, over Bluetooth; protocol from
  [DS4-Sound-Link](https://github.com/abh1shekbana/DS4-Sound-Link)) — 32 kHz capture,
  built-in SBC encoder (joint stereo, 8 subbands, 16 blocks, bitpool 48, 109-byte frames),
  4 frames per `0x17` report every 16 ms; route and volume through the `0x11` control
  report, which is armed only while streaming. Speaker output is downmixed to mono. The
  "buffer length" setting only applies to the DualSense. The USB wireless adapter and
  USB cable already show up as a native Windows audio device.
- **Automatic output switching** — in *Auto* the route follows the headset jack
  (DualSense: input report byte 53, bit 0; DualShock 4: input `0x11` byte 32, bit 5):
  plug a headset in and audio moves to the jack, unplug it and it moves back to the
  speaker. Speaker / headset can also be forced.
- **System tray** — minimizing the window (or `T` / `Esc`) hides it to the tray;
  left-click the tray icon to bring it back; right-click for stream / quit.
- **Live controller view** — a drawing of the connected controller at the top of the window:
  buttons light up as you press them, the speaker grille while audio plays on the speaker,
  the jack while a headset is plugged in.
- **Game overlay** — `Ctrl+Alt+D` on the keyboard, or **PS + Triangle** on the controller,
  brings the window up on top of a game (borderless / windowed) with the focus, so the
  controller can change settings; the same shortcut hides it again. Exclusive-fullscreen
  games cannot be drawn over.
- **Mute button toggles streaming** — on a DualSense, pressing the mic mute button turns
  streaming on or off, also while a game has the focus or the window is in the tray. Its
  light is on while audio streams to the controller.
- **Xbox Game Bar widget** — a DualSound widget for Game Bar (`Win+G`) shows the controller
  and audio status and has the stream / output / volume controls, on top of any game; it
  can also start the app. See [Xbox Game Bar widget](#xbox-game-bar-widget).
- **Auto update** — checks the [latest GitHub release](https://github.com/northvector/DualSound/releases/latest)
  at start and every 6 hours, downloads the new `.exe` and swaps it in; it runs on the next
  launch, or right away with `U`. `U` also checks now; turn it off in the settings. The
  version and update status are shown at the bottom of the window.
- **Settings** persist in `%APPDATA%\DualSenseAudio\settings.json`; a log is written next
  to it (press `L` to show it in the window).

## Build

Requires Rust (MSVC toolchain) and the Visual Studio C++ Build Tools (for the linker and
the Windows SDK).

```powershell
cargo build --release
.\target\release\dualsense-audio.exe
```

Options: `--minimized` (start in the tray), `--no-conhost` (stay in the current terminal;
Windows Terminal tabs cannot be hidden, so by default the app reopens itself in a classic
console window).

## Xbox Game Bar widget

The widget in [`gamebar/`](gamebar) is a small UWP app made with the
[Xbox Game Bar SDK](https://learn.microsoft.com/gaming/game-bar/guide/widgets-sdk). It
controls the running app through a local API on `127.0.0.1:47921` (only accepted from this
PC), and starts it through the `dualsound:` link the app registers on first run.

**Install:** the widget is bundled into `dualsense-audio.exe`. Right-click the tray icon ›
**Install Xbox Game Bar widget**, or run `dualsense-audio --install-widget` (it asks for
administrator rights). It trusts the widget's self-signed *CN=Northvector* certificate for
app packages, installs the package, and allows the widget to reach the app on `127.0.0.1`
(Windows blocks that for Store-style apps by default). Then open Game Bar (`Win+G`) ›
Widget menu › **DualSound**. Install again after an update to get the newer widget.
`gamebar\install.ps1 -Uninstall` removes it.

The widget window sizes itself to its content.

**Build:** needs the same Visual Studio C++ Build Tools as the app (with the UWP/"store"
C runtime, included by default) and the Windows SDK — no Visual Studio UWP workload:

```powershell
powershell -ExecutionPolicy Bypass -File gamebar\build.ps1
```

The signed package, certificate and `install.ps1` land in `gamebar\dist`; build the widget
before `cargo build` so the exe bundles it (without it the exe builds fine, just with no
widget and a build warning). The first build
downloads the Game Bar SDK from nuget.org and creates the signing certificate in your user
certificate store.

## Releasing

Bump `version` in `Cargo.toml`, commit, then push a matching tag:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

The *Release* workflow builds `dualsense-audio.exe` and publishes it as a GitHub release;
running copies pick it up through auto update. The icon is drawn by
`assets/make-icon.ps1` (re-run it after changing the design).

## Keys

`↑↓` select · `←→`/`Enter` change · `S` stream · `L` show/hide log · `U` update ·
`Ctrl+Alt+D` overlay · `T`/`Esc` to tray · `Q` quit

The controller works too, while the window is in front (in a game it does nothing here):
D-pad or left stick select/change (hold to repeat) · Cross change · Triangle stream ·
Circle to tray. PS + Triangle toggles the overlay at any time.
