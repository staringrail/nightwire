# Nightwire

Use the microphone and webcam from your Windows PC on another computer, through a Raspberry Pi 4 that shows up as an ordinary **USB microphone and webcam**.

![A Raspberry Pi 4 plugged into a MacBook, with Photo Booth showing the picture from the PC's webcam](docs/nightwire.jpg)

*The Pi on the left feeds the MacBook. Photo Booth is showing the webcam on the Windows PC.*

```
 Windows PC                      Raspberry Pi 4                  Mac
┌─────────────┐   home network   ┌──────────────┐    USB-C    ┌───────────────┐
│ mic, webcam │ ───────────────► │ nightwire-pi │ ──────────► │ Nightwire Mic │
│  tray app   │ ◄─────────────── │              │  one cable  │ Nightwire Cam │
└─────────────┘  "Mac needs it"  └──────────────┘             └───────────────┘
```

I have a good mic and webcam on my gaming PC and take calls on a MacBook in the same room. Nightwire connects the two without moving cables, and with nothing to install on the Mac.

## Features

- **Nothing to install on the receiving computer.** It sees a normal USB microphone and webcam, over the one cable that also powers the Pi.
- **720p at 30 fps** all the way through, and uncompressed 48 kHz sound.
- **The mic and webcam turn on only when they're needed.** When an app on the Mac opens one, the PC starts it. A few seconds after the app closes it, it goes off and nothing more is sent.
- **Short delay.** Sound travels in 5 ms packets, and the Pi keeps looking for the shortest safe buffer.
- **Handles Wi-Fi hiccups.** Every sound packet repeats the one before it, and lost pieces of a picture are sent again.
- **A tray app** to allow or block the mic and webcam, a mic picker and start with Windows.
- **Small.** Both programs are Rust, about 1 MB or less each.

## What you need

- A **Raspberry Pi 4** with a microSD card
- A USB-C cable that carries **data**, not only power
- A Windows PC with a microphone and a webcam that offers 1280x720
- The PC and the Pi on the same home network

It has been used with one setup so far: Windows, a Logitech C920, a Raspberry Pi 4 and Zoom on a MacBook. Other webcams, and other computers on the receiving end, should work but are untested. If you try one, please open an issue and say how it went.

## Setup

The [setup guide](docs/setup.md) goes step by step. Download and unpack the zip from [Releases](../../releases), or clone this repository and build the tray app with `pc\build.bat` (needs [Rust](https://rustup.rs)). Then:

1. Put Raspberry Pi OS Lite (64-bit) on the card, with hostname `nightwire`, your Wi-Fi and SSH.
2. Copy the `pi` folder to the Pi and run `sudo bash pi/install.sh`, then reboot.
3. On the PC, run `allow-firewall.bat` as administrator, then `start-nightwire.bat`.
4. Plug the Pi's USB-C port into the Mac and pick **Nightwire Mic** and **Nightwire Cam**.

## Security

The stream between the PC and the Pi is **not encrypted, and devices don't prove who they are**. Someone on the same network could watch or listen in. They could also pose as the Pi and switch on your mic and webcam. Use Nightwire only on a home network you trust, never on public, shared or office Wi-Fi.

The two switches in the tray menu always win: when a device is not allowed, nothing can turn it on.

If the receiving computer belongs to your employer or school, check that their rules allow it.

## How it works

[How it works](docs/how-it-works.md) covers the design, and what it took to reach a smooth 30 frames a second.

| Folder | What it is |
|---|---|
| `pc/sender` | The Windows tray app |
| `pc/proto` | The network format, also used on the Pi |
| `pi` | The Raspberry Pi program and its installer |

Tests: `cargo test` in `pc`. The Pi program needs its libraries, so run its tests on the Pi, in `pi`, after installing.

## Credits

- [uvc-gadget](https://gitlab.freedesktop.org/camera/uvc-gadget) speaks the USB webcam protocol on the Pi (LGPL-2.1-or-later; the installer downloads and builds it)
- [cpal](https://github.com/RustAudio/cpal), [jpeg-encoder](https://github.com/vstroebel/jpeg-encoder), [socket2](https://github.com/rust-lang/socket2) and [windows-rs](https://github.com/microsoft/windows-rs) in the tray app
- Built together with [Claude](https://claude.ai)

## License

[MIT](LICENSE)
