<p align="center"><img src="assets/icon.png" width="96" alt="DualSound icon"></p>

# DualSound

Use your DualSense / DualShock 4 speaker and headset jack wirelessly, without the official
dongle. DualSound streams Windows audio over Bluetooth to the
controller speaker or headset jack, from a native egui window that minimizes to the tray.

Made by **Northvector**.

## Features

- **Controller microphone over Bluetooth** (experimental, Windows x64) — press `M`
  to expose a separate Windows input for games and voice chat. See [Microphone](#microphone).
- **Audio out over Bluetooth** — WASAPI loopback of any Windows playback device, Opus
  (2 × 200-byte CBR frames per `0x39` report, 21.333 ms pacing, 512→480 "ClockFix").
- **DualShock 4 support** (v1 `0x05C4`, v2 `0x09CC`, over Bluetooth; protocol from
  [DS4-Sound-Link](https://github.com/abh1shekbana/DS4-Sound-Link)) — 32 kHz capture,
  built-in SBC encoder (joint stereo, 8 subbands, 16 blocks, bitpool 48, 109-byte frames),
  4 frames per `0x17` report every 16 ms; route and volume through the `0x11` control
  report, which is armed while streaming or recording from its headset microphone.
  Speaker output is downmixed to mono. The
  "buffer length" setting only applies to the DualSense. The USB wireless adapter and
  USB cable already show up as a native Windows audio device.
- **Automatic output switching** — in *Auto* the route follows the headset jack
  (DualSense: input report byte 53, bit 0; DualShock 4: input `0x11` byte 32, bit 5):
  plug a headset in and audio moves to the jack, unplug it and it moves back to the
  speaker. Speaker / headset can also be forced.
- **System tray** — minimizing the window (or `T` / `Esc`) hides it to the tray;
  left-click the tray icon to bring it back; right-click for stream / quit.
- **Multiple controllers** — pair two or more DualSense, DualSense Edge or DualShock 4
  controllers in Windows Bluetooth settings. Click **Start streaming** to play the same
  source on all of them. Controllers can join and leave during playback. Volume and
  route settings are shared. Auto follows each headset jack independently.
- **Controller view** — each connection has a numbered entry with its model image,
  connection and output status. USB devices use Windows audio directly.
- **Game overlay** — `Ctrl+Alt+D` on the keyboard, or **PS + Triangle** on the controller,
  brings the window up on top of a game (borderless / windowed) with the focus, so the
  controller can change settings; the same shortcut hides it again. Exclusive-fullscreen
  games cannot be drawn over.
- **Mute button** — while the mic is on, pressing this stops microphone capture.
  Otherwise, pressing the DualSense mic mute button turns
  streaming on or off, also while a game has the focus or the window is in the tray. Its
  light is on while audio streams to the controller with the mic off.
- **Xbox Game Bar widget** — a DualSound widget for Game Bar (`Win+G`) shows the controller
  and audio status and has the stream / output / volume controls, on top of any game; it
  can also start the app. See [Xbox Game Bar widget](#xbox-game-bar-widget).
- **Auto update** — checks the [latest GitHub release](https://github.com/northvector/DualSound/releases/latest)
  at start and every 6 hours, downloads the new `.exe` and swaps it in; it runs on the next
  launch, or right away with `U`. `U` also checks now; turn it off in the settings. The
  version and update status are shown at the bottom of the window.
- **Settings** persist in `%APPDATA%\DualSenseAudio\settings.json`; a log is written next
  to it (press `L` to show it in the window).

## Microphone

1. Save your work and finish transfers to USB devices. From the DualSound tray menu
   choose **Install mic driver** once, or run `dualsound --install-mic`. Approve the
   administrator prompt and keep the default installation folder. **Setup restarts
   USB 3.0 hubs**, so attached devices can temporarily disconnect. Restart Windows
   if prompted. Playback alone never requires this setup.
2. Connect a DualSense, DualSense Edge, or DualShock 4 with a microphone-equipped
   headset over Bluetooth. Press **M** or enable the microphone control. Only one
   controller supplies the mic at a time; its number appears beside the control.
   A connected DualSense headset mic takes priority over its built-in mic.
   Playback can be on or off.
3. Choose **DualSound Microphone** in Windows Sound input settings or in Discord or
   your game. Enable the mic before launching games that only list devices at startup.
   Check the Windows input meter while speaking. DualSound shows **waiting** until
   controller audio arrives, **receiving** while packets arrive, and **live** with
   a peak level when it delivers decoded audio to the USB host.
4. Press **M** or the controller mute button to stop and remove the virtual microphone.
   Applications may switch to another input when it disappears. The mic stays off
   after a disconnect or restart.

The x64 release embeds the signed [USBip 0.9.8.1 setup](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1)
([BSD license](mic/LICENSE-usbip.txt)). Its compact setup installs the USB host driver
and command-line client. DualSound serves a USB Audio Class 1 microphone on a temporary
loopback port, decoding DualSense Opus or DualShock 4 SBC/mSBC packets to 48 kHz mono PCM. No cable app
or physical mic modification is needed. To uninstall, close DualSound and remove USBip
in Windows Settings → Apps if no other software uses it.

### Mic boost and echo cancellation

Use the Mic boost slider and Echo cancellation checkbox for DualSense microphones.
Both settings start off and are saved between sessions. DualShock 4 headset capture
currently uses the headset's raw gain.

- **Mic boost** raises the signal from 0 to +24 dB in 3 dB steps. Try +6 dB for a
  quiet voice. A soft limiter rounds off loud peaks. Lower the boost if the live
  peak often reaches 100% or speech sounds distorted.
- **Echo cancel** uses [AEC3](https://crates.io/crates/aec3) to reduce playback
  picked up by the microphone before applying boost. It uses the audio DualSound
  streams to the controller as its reference and bypasses cancellation when streaming
  stops. It cannot cancel unrelated room noise or audio from other sources.

These controls run inside DualSound and require no driver changes.

## Build

Requires Rust (MSVC toolchain) and the Visual Studio C++ Build Tools (for the linker and
the Windows SDK).

```powershell
.\mic\bundle.ps1  # download and verify the x64 installer for embedding (optional)
cargo build --release
.\target\release\dualsound.exe
```

Use `--minimized` or select **Start in tray** to launch hidden.

## Xbox Game Bar widget

The widget in [`gamebar/`](gamebar) is a small UWP app made with the
[Xbox Game Bar SDK](https://learn.microsoft.com/gaming/game-bar/guide/widgets-sdk). It
controls the running app through a local API on `127.0.0.1:47921` (only accepted from this
PC), and starts it through the `dualsound:` link the app registers on first run.

**Install:** the widget is bundled into `dualsound.exe`. Right-click the tray icon ›
**Install Xbox Game Bar widget**, or run `dualsound --install-widget` (it asks for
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

The *Release* workflow builds `dualsound.exe` and publishes it as a GitHub release;
running copies pick it up through auto update. The icon is drawn by
`assets/make-icon.ps1` (re-run it after changing the design).

## Keys

`Tab` / `Shift+Tab` focus · `←→` adjust · `Enter` activate · `S` stream · `M` microphone · `L` show/hide log · `U` update ·
`Ctrl+Alt+D` overlay · `T`/`Esc` to tray · `Q` quit

The controller works too, while the window is in front (in a game it does nothing here):
D-pad or left stick up/down moves focus, left/right adjusts sliders · Cross activates · Triangle stream ·
Circle to tray. PS + Triangle toggles the overlay at any time.
