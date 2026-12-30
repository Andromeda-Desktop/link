<p align="center">
  <img src="dist/icons/hicolor/256x256/apps/org.andromeda.Link.png" width="128" alt="Andromeda Link logo">
</p>

<h1 align="center">Andromeda Link</h1>

<p align="center">Your Android phone and your desktop as one.</p>

<p align="center">
  <img src="docs/screenshots/desktop-home.jpg" alt="Link on the desktop: the connected phone, its controls, and what is waiting">
</p>

## Desktop app

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/desktop-messages.jpg" alt="Messages"><br><b>Messages:</b> read and answer the phone's texts</td>
    <td width="50%"><img src="docs/screenshots/desktop-files.jpg" alt="Files"><br><b>Files:</b> browse the phone's storage</td>
  </tr>
</table>

## Android app

<p align="center">
  <img src="docs/screenshots/android-home.jpg" width="300" alt="Link on Android: the connected desktop and its switches">
  &nbsp;&nbsp;
  <img src="docs/screenshots/android-sharing.jpg" width="300" alt="Link on Android: what this phone shares with the desktop">
</p>

## Features

- Clipboard, files and links between the phone and the desktop
- Notifications with replies, texts and calls on the desktop
- The phone's screen on the desktop, with control
- The phone as the desktop's webcam, microphone or speaker
- Media controls and Find my phone
- Direct and end-to-end encrypted, with no cloud account

You choose what each desktop may use, on the phone.

## Download

| What | Get it |
| --- | --- |
| **Phone app** (Android 10+) | [app-release.apk](https://github.com/Andromeda-Desktop/link/releases/latest/download/app-release.apk) |
| **macOS** (Apple silicon, macOS 26+) | [Andromeda-Link-macos-arm64.zip](https://github.com/Andromeda-Desktop/link/releases/latest/download/Andromeda-Link-macos-arm64.zip) |
| **Linux** (Arch, Debian, Ubuntu, Fedora) | `andromeda-link` and `andromeda-link-window` on the [release page](https://github.com/Andromeda-Desktop/link/releases/latest) |

Open Link on the desktop, choose to pair a phone, and scan the code with the phone app.

Link is part of the [Andromeda desktop](https://github.com/Andromeda-Desktop/desktop).

### Control the desktop from anywhere

The phone reaches the desktop over [Tailscale](https://tailscale.com) when both are signed in to the same account.
Screen control stays off there, as nobody at the desktop may see it. To allow it on Linux, run
`systemctl --user edit andromeda-linkd`, add these lines, and restart the service:

```ini
[Service]
Environment=LINK_REMOTE_FROM_ANYWHERE=1
```

If tailscaled runs with `--tun=userspace-networking`, the desktop has no Tailscale interface to announce. Add its address
too, from `tailscale ip -4`: `Environment=LINK_EXTRA_ADDRESSES=100.x.y.z`. The phone learns it when it next connects.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE). Releases up to and including v0.2.8 are MIT.
