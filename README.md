<div align="center">

<img src="assets/dev.zenterm.Terminal.svg" width="112" alt="">

# zenterm

**A calm terminal that helps you.**

It finishes your commands, finds the ones you forgot, and keeps many shells tidy in one window.<br>
Everything works right after the install. No plugins, no config file.

[![release](https://img.shields.io/github/v/release/taliyuh/zenterm?style=flat-square&label=release&labelColor=161618&color=0A84FF)](https://github.com/taliyuh/zenterm/releases/latest)
[![Linux](https://img.shields.io/badge/for-Linux-0A84FF?style=flat-square&labelColor=161618)](#install)
[![Rust and GTK 4](https://img.shields.io/badge/made%20with-Rust%20%2B%20GTK%204-0A84FF?style=flat-square&labelColor=161618)](#how-it-works)
[![MIT licence](https://img.shields.io/badge/licence-MIT-0A84FF?style=flat-square&labelColor=161618)](LICENSE)

[**Install**](#install) · [What it does](#what-it-does) · [Shortcuts](#shortcuts) · [Settings](#settings) · [Limits](#limits)

<a href="https://cdn.jsdelivr.net/gh/taliyuh/zenterm@main/docs/media/zenterm.mp4"><img src="docs/media/hero.webp" width="100%" alt="zenterm completing a command, searching the history, moving a pane, copying a link with one letter, entering a container, and switching to the light theme"></a>

[▶ **Watch the whole film**](https://cdn.jsdelivr.net/gh/taliyuh/zenterm@main/docs/media/zenterm.mp4) (99 seconds, with sound)

<img src="docs/media/numbers.svg" width="100%" alt="0 network requests: nothing leaves your computer. 0.03 ms to suggest one of 10,000 commands. 1.7 seconds to print 150 MB of text. 6.5 MB for the whole program.">

</div>

## If you know the default terminal

You already know how to use zenterm. It runs the same shell, with the same commands. The difference is in the small things you do all day:

| You want to | The usual way | In zenterm |
|:--|:--|:--|
| Run a long command from last week | Press <kbd>↑</kbd> until it shows up | Type its first letters, press <kbd>→</kbd> |
| Find a command by one word you remember | `history \| grep …`, then copy it | <kbd>Ctrl</kbd> <kbd>R</kbd>, type the word |
| Copy what a command printed | Scroll up, drag down, hope | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Y</kbd> |
| Copy a link, a path or a commit ID | Aim with the mouse | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Space</kbd>, then one letter |
| See two things at once | Open and arrange a second window | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>E</kbd> |
| Know when a long job is done | Keep looking | A green dot on its tab, and the time it took |
| Know which machine you are typing on | Read the prompt closely | The tab has the colour of the place |

And if you remember only one shortcut, take <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>P</kbd>. It opens a list of everything zenterm can do, and shows the keys for next time.

## What it does

<table>
<tr>
<td width="50%" valign="top">
<img src="docs/media/ghost.webp" width="100%" alt="Grey text completes a command as it is typed">
<h3>Finishes your commands</h3>
The rest of the command appears in grey while you type. <kbd>→</kbd> takes all of it, <kbd>Ctrl</kbd> <kbd>→</kbd> one word. zenterm looks at the folder you are in, what you ran just before, and what worked.
</td>
<td width="50%" valign="top">
<img src="docs/media/history.webp" width="100%" alt="A search box lists earlier commands that match a word">
<h3>Finds any command again</h3>
<kbd>Ctrl</kbd> <kbd>R</kbd> searches everything you have run. One word is enough, or just a few of its letters. Your bash, zsh and fish history is there from the first start.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/media/splits.webp" width="100%" alt="A pane is dragged to another place, with a preview of where it will land">
<h3>Moves panes with the mouse</h3>
Split the window, then drag a pane where you want it. A preview shows where it will land. Drop it on the title bar to make it a tab, or outside to make it a window.
</td>
<td valign="top">
<img src="docs/media/tabs.webp" width="100%" alt="A green dot appears on a tab when its command finishes">
<h3>Says when it’s done</h3>
A tab spins while its command runs, and gets a green dot when a long one finishes. Point at a tab to see what ran, for how long, and on which Git branch.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/media/copy.webp" width="100%" alt="Links and paths on the screen are marked with letters; pressing one copies it">
<h3>Copies without aiming</h3>
Every link, path, IP address and commit ID on the screen gets a letter. Press it to copy, with <kbd>Shift</kbd> to paste it right away, with <kbd>Ctrl</kbd> to open it.
</td>
<td valign="top">
<img src="docs/media/paste.webp" width="100%" alt="A warning shows a second command hidden in the pasted text">
<h3>Looks before you paste</h3>
A website can hide a second command in the text you copy. zenterm shows you what is really in there, and waits for your answer.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/media/places.webp" width="100%" alt="The window is tinted amber in a container and violet over SSH">
<h3>Shows where you are</h3>
Amber in a container, violet on another computer, red as root. <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>D</kbd> lists your Docker and Podman containers, and starts a stopped one for you.
</td>
<td valign="top">
<img src="docs/media/palette.webp" width="100%" alt="The command list, filtered by the word split">
<h3>One list for everything</h3>
<kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>P</kbd> finds every action by name. You never have to look up how to do something.
</td>
</tr>
</table>

These are recordings of the real app. Only the files and names in them are made up.

<details>
<summary><b>And the rest</b></summary>
<br>

**Panes and tabs**
- <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Z</kbd> makes one pane fill the window, and brings the others back.
- <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>I</kbd> types into all panes of a tab at once.
- <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>G</kbd> puts several tabs side by side in one.
- Pull a tab out of the window, and it becomes a window of its own.
- zenterm can open your last tabs, panes and folders again at the next start. Turn it on in the settings.

**Reading output**
- <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>F</kbd> searches everything on the screen and above it, also with regular expressions.
- <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>↑</kbd> jumps back to where the last command started.
- Commands that take longer than 3 seconds leave their time next to the next prompt.
- Click four times to select a command with everything it printed.
- Hold <kbd>Ctrl</kbd> and click a link to open it.
- Pictures in the terminal (Kitty and Sixel), emoji, and ligatures such as `=>` and `!=`.

**Safety**
- A program in the terminal can’t read your clipboard, and can’t slip hidden characters into the window title.
- The command history is a file only you can read. A command that starts with a space is not kept.
- zenterm has no network code. No account, no telemetry, no update check.

**Light on the computer**
- Text is drawn on the graphics card.
- A terminal you are not using does almost nothing: eight idle tabs wake the processor about three times a second.

</details>

## Install

**Ubuntu 26.04 or newer**, on a computer with an Intel or AMD processor:

1. Download [**zenterm_0.2.1_amd64.deb**](https://github.com/taliyuh/zenterm/releases/download/v0.2.1/zenterm_0.2.1_amd64.deb) (2 MB).
2. Install it:

```bash
sudo apt install ~/Downloads/zenterm_0.2.1_amd64.deb
```

zenterm is now in your app menu. Updates come together with those for the rest of your system.

<details>
<summary><b>Arch and other new systems</b></summary>
<br>

This works where GTK is 4.20, libadwaita 1.8 and glibc 2.43 or newer. On Arch, get the libraries and the font first:

```bash
sudo pacman -S --needed gtk4 libadwaita ttf-fira-code
```

Then download and install zenterm:

```bash
curl -L https://github.com/taliyuh/zenterm/releases/download/v0.2.1/zenterm-0.2.1-x86_64.tar.gz | tar xz && ./zenterm-0.2.1-x86_64/install.sh
```

It goes into `~/.local`, so it needs no root and changes nothing else.

</details>

<details>
<summary><b>Fedora 43, or build it yourself</b></summary>
<br>

You need GTK 4.20 and libadwaita 1.8 or newer. First get what zenterm is built with. On Fedora:

```bash
sudo dnf install git cargo gtk4-devel libadwaita-devel fira-code-fonts
```

On Ubuntu:

```bash
sudo apt install git cargo libgtk-4-dev libadwaita-1-dev fonts-firacode
```

On Arch:

```bash
sudo pacman -S --needed git base-devel rust gtk4 libadwaita ttf-fira-code
```

Then build and install it:

```bash
git clone https://github.com/taliyuh/zenterm && cd zenterm && ./install.sh
```

This takes a few minutes. zenterm goes into `~/.local`, so it needs no root and changes nothing else.

</details>

<details>
<summary><b>Make it your default terminal</b></summary>
<br>

On Ubuntu 26.04 and other desktops that use `xdg-terminal-exec`:

```bash
echo dev.zenterm.Terminal.desktop > ~/.config/xdg-terminals.list
```

Delete that file to go back.

</details>

<details>
<summary><b>Update or remove it</b></summary>
<br>

zenterm never checks for updates by itself. If you installed the `.deb`, apt does it, together with the rest of your system:

```bash
sudo apt update && sudo apt upgrade
```

For this, the `.deb` adds the zenterm package source to apt, and the key that proves an update is genuine. If you don’t want it, delete `/etc/apt/sources.list.d/zenterm.sources`. It stays deleted.

**Version 0.1.0 can’t do this yet.** If you have it, install the newest `.deb` from the [releases page](https://github.com/taliyuh/zenterm/releases) by hand, once. After that, updates come through apt.

If you used the `.tar.gz`, install the new one from the releases page the same way. If you built zenterm yourself, run `git pull && ./install.sh` in the `zenterm` folder.

To remove the `.deb`, and the package source with it:

```bash
sudo apt purge zenterm
```

To remove any other install:

```bash
rm ~/.local/bin/zenterm ~/.local/share/applications/dev.zenterm.Terminal.desktop ~/.local/share/icons/hicolor/scalable/apps/dev.zenterm.Terminal.svg
```

Your settings stay in `~/.config/zenterm`, your command history in `~/.local/state/zenterm`.

</details>

<details>
<summary><b>What changed in each version</b></summary>
<br>

**0.2.1**
- Full-screen programs get every key, mouse click and scroll the way they expect it.
- <kbd>Ctrl</kbd> <kbd>↑</kbd> and <kbd>Ctrl</kbd> <kbd>↓</kbd> move between the lines of a long command.
- You can change the shortcuts in `config.toml`, and see them all in the “Keyboard Shortcuts” window.
- zenterm asks before it closes a pane, tab or window where a program is still running.
- Resizing the window no longer loses or repeats lines.
- Better emoji, box lines and underlines, and text colours that stay readable on a light background.

**0.2.0**
- If you installed the `.deb`, updates come through apt.
- Links are underlined when you point at them, open the right address, and can be copied with a right click.
- <kbd>Ctrl</kbd> <kbd>Enter</kbd> starts a new line without running the command.

**0.1.0**
- The first version.

</details>

## Shortcuts

| Keys | What they do |
|:--|:--|
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>P</kbd> | **Find any action** |
| <kbd>→</kbd> / <kbd>Ctrl</kbd> <kbd>→</kbd> | Take the grey text / one word of it |
| <kbd>Ctrl</kbd> <kbd>R</kbd> | Search the command history |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>C</kbd> / <kbd>V</kbd> | Copy / paste |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Y</kbd> | Copy the last command and its output |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Space</kbd> | Copy a link, path or ID by its letter |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>F</kbd> | Find in the output |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>T</kbd> / <kbd>W</kbd> | New tab / close |
| <kbd>Ctrl</kbd> <kbd>1</kbd> … <kbd>9</kbd> | Go to a tab |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>E</kbd> / <kbd>O</kbd> | Split to the right / down |
| <kbd>Alt</kbd> + arrows | Go to another pane |
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> + arrows | Make the pane larger or smaller |
| <kbd>Alt</kbd> + drag | Move a pane |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>D</kbd> | Open a shell in a container |
| <kbd>Ctrl</kbd> <kbd>,</kbd> | Settings |

## Settings

Press <kbd>Ctrl</kbd> <kbd>,</kbd> to choose the theme, the font, the cursor and how careful pasting should be. Changes show at once.

If you like files better, everything is also in `~/.config/zenterm/config.toml`, and zenterm applies it when you save:

```toml
[appearance]
color_scheme = "dark"      # system, dark, light
accent = "#E0A458"         # zen, system, or any colour

[font]
family = "JetBrains Mono"
size = 13

[tabs]
restore_session = true     # open the last tabs and folders again
```

## How it works

<img src="docs/media/how-it-works.svg" width="100%" alt="zenterm-pty starts your shell and reads its output, zenterm-vt turns it into a grid of characters, zenterm-render draws the grid on the graphics card, and zenterm-app is the window. The keys you press go back to the shell. zenterm-config holds the settings.">

Each box is a folder in [`crates`](crates). [`zenterm-vt`](crates/zenterm-vt) builds on the terminal core of [Alacritty](https://github.com/alacritty/alacritty).

To work on it, build and test with:

```bash
cargo test --workspace
```

```bash
cargo run --release -p zenterm-app
```

[`scripts/package.sh`](scripts/package.sh) makes the `.deb` and the `.tar.gz`, [`scripts/apt-repo.sh`](scripts/apt-repo.sh) the apt repository, and [`scripts/guibench.sh`](scripts/guibench.sh) measures speed and memory.

<details>
<summary><b>Where the numbers come from</b></summary>
<br>

Measured with version 0.1.0 on a laptop with an AMD Ryzen 5 7535HS and Ubuntu 26.04:

- **0.03 ms**: the slowest of nine beginnings of a command, each tried 400 times (middle value), with 10,000 different commands in the history.
- **1.7 s**: `cat` of a 150 MiB log in colour, middle of three runs of `scripts/guibench.sh`. That is 89 MiB per second.
- **Three times a second**: how often the main thread wakes up with one or eight idle tabs, from the same script.
- **6.5 MB**: the size of `target/release/zenterm`.
- **0 network requests**: there is no networking code in [`crates`](crates). Links open in your browser, and containers through the `docker` or `podman` command.

</details>

## Limits

zenterm is young: this is version 0.2.

- It needs a recent Linux. GTK 4.20 came out in 2025, so Ubuntu 24.04 and Debian 13 are too old.
- Grey suggestions, times and jumping between commands work in bash, zsh and fish on your own computer. In a container or over SSH you get the colours, tabs and panes, but no suggestions.
- After a picture is drawn, the next prompt can sit on top of it.

Something is broken or missing? [Open an issue](https://github.com/taliyuh/zenterm/issues).

## Licence

[MIT](LICENSE)
