<img src="assets/icon.svg" width="64" height="64" alt="">

# Scroll Rack

A companion for Magic: The Gathering on Windows, macOS and Linux: search every card, build decks, and keep track of your collection.

## Install

The files are on the page of the [latest release](https://github.com/alexrr20/scrollrack/releases/latest). After installing it once, Scroll Rack keeps itself up to date: when a new version is ready, there's a button for it at the top of the window. Otherwise it's installed the next time you open the app.

### Windows

Download [Setup.exe](https://github.com/alexrr20/scrollrack/releases/latest/download/dev.scrollrack.desktop-win-Setup.exe) and open it. It doesn't need administrator rights. Windows doesn't know the app yet, so it may say that it protected your PC: press **More info**, then **Run anyway**.

### macOS

Needs macOS 12 or newer. Open Terminal, paste this line and press return:

```
curl -fsSL https://raw.githubusercontent.com/alexrr20/scrollrack/main/tools/install-macos.sh | sh
```

Without Terminal:

1. Download [the zip](https://github.com/alexrr20/scrollrack/releases/latest/download/dev.scrollrack.desktop-osx-Portable.zip) and open it.
2. Move Scroll Rack to your **Applications** folder. It can't update itself anywhere else.
3. Open it. macOS says that it can't check the app.
4. Open **System Settings → Privacy & Security**, scroll down, and press **Open Anyway**.

### Linux

Download [the AppImage](https://github.com/alexrr20/scrollrack/releases/latest/download/dev.scrollrack.desktop.AppImage) for 64-bit Intel and AMD processors, put it where it can stay, and make it executable:

```
chmod +x dev.scrollrack.desktop.AppImage
```

It needs FUSE (`fusermount`), which most distributions have, and glibc 2.39 or newer, as in Ubuntu 24.04.

### Your decks and collection

They are kept apart from the app, so neither an update nor uninstalling touches them:

| System | Folder |
|---|---|
| Windows | `%LOCALAPPDATA%\scrollrack\data` |
| macOS | `~/Library/Application Support/Scroll Rack` |
| Linux | `~/.local/share/scrollrack` |

Before an update changes how they're stored, the app puts a copy of them there first: `user-before-update-….sqlite`.

---

Created in [T3 Code](https://t3.codes).
