# OpenCraft 0.3.1

OpenCraft 0.3.1 is a UI and typography release built on the existing
**version 10** save archive and v3 texture pack format. It is fully compatible
with worlds created or upgraded by 0.3.0, and version 1-9 saves still load and
migrate forward to **version 10** on the next save.

## Highlights

- **Modern Voxel UI rework.** All non-playing menus and in-game overlays now
  share an obsidian-slate voxel design system (`src/ui/theme.rs`,
  `src/ui/menu_view.rs`) with bevelled panels, accent strips, buttons, tabs,
  input fields, sliders, toggle pills, keycaps, callout banners, tooltips,
  scrollable Load Game rows, HUD stat/status pills, voxel hotbar backing,
  inventory/chest/palette chrome, and vista title shadow + voxel decorations.
- **Categorized Settings menu.** Settings are now split into **Graphics**,
  **Controls**, **Audio**, and **Packs** tabs, supporting both mouse clicks and
  keyboard (`Tab`, `Left`/`Right`) navigation, `[-]`/`[+]` value steppers, and
  automatic keybind capture cancellation when switching tabs.
- **Monocraft default font.** OpenCraft now bundles **Monocraft** v4.2.1
  (SIL Open Font License 1.1) as the embedded default voxel font while keeping
  system font fallbacks, with its license notice included in `LICENSE`.
- **Save and pack compatibility.** Worlds remain on **version 10** (compatible
  with 0.3.0; version 1-9 saves still upgrade on next save), and resource packs
  continue to use `format_version = 3`.

## Downloads

| Platform | Archive |
| --- | --- |
| Linux (x86_64, glibc) | `opencraft-0.3.1-x86_64-unknown-linux-gnu.tar.gz` |
| Windows (x86_64) installer | `opencraft-0.3.1-x86_64-pc-windows-msvc-setup.exe` |
| Windows (x86_64) portable | `opencraft-0.3.1-x86_64-pc-windows-msvc.zip` |

The two portable archives ship the `opencraft` binary for that platform, the
`config/`, `worldgen/`, and `packs/default/` directories, and `LICENSE` (which
includes the MIT license and the Monocraft SIL OFL 1.1 notice). Neither archive
contains `saves/`, `settings.toml`, or any user pack outside `packs/default/`,
so your worlds and settings stay intact across upgrades. The Windows setup
executable installs the same files for the current user.

## Linux

1. Download `opencraft-0.3.1-x86_64-unknown-linux-gnu.tar.gz`.
2. Extract it: `tar xzf opencraft-0.3.1-x86_64-unknown-linux-gnu.tar.gz`.
3. From the extracted directory, run `./opencraft`.

The build needs ALSA, so install `libasound2` (Debian/Ubuntu:
`sudo apt install libasound2`) if the game reports a missing audio library. The
binary is built on the Ubuntu 24.04 GitHub Actions runner (`glibc 2.39` floor).

## Windows

1. Download `opencraft-0.3.1-x86_64-pc-windows-msvc-setup.exe` and run it.
2. The installer places OpenCraft in `%LOCALAPPDATA%\OpenCraft`, adds a Start
   Menu shortcut, and registers an uninstall entry under **Settings > Apps**
   without requiring administrator approval.
3. Launch OpenCraft from the Start Menu. Settings, saves, and packs stay in
   the install folder next to the game.

The portable `opencraft-0.3.1-x86_64-pc-windows-msvc.zip` is also published:
extract it and run `opencraft.exe` from the extracted folder.

The Windows build links the C runtime statically, so it does not require the
Visual C++ Redistributable. The build is unsigned, so the first launch of the
installer or the game shows a SmartScreen warning. Choose **More info**, then
**Run anyway**.

## Save compatibility

- The world archive format remains **version 10**, matching 0.3.0.
- Worlds saved in 0.3.0 load directly in 0.3.1 and vice versa.
- Version 1-9 worlds load through the migration reader and upgrade to **version 10**
  on the next save. Keep a backup before loading older worlds if you may return
  to 0.2.x or earlier.

See [docs/SAVE-NOTES.md](../SAVE-NOTES.md) for the version 10 archive layout
and migration details.

## First run and file layout

`config/`, `worldgen/`, and `packs/default/` ship next to the binary inside the
archive. `saves/` and `settings.toml` are created in the current working
directory when you first save or change a setting, so run the game from a
writable directory. Put additional texture or content packs inside `packs/` in
that working directory.

## Known caveats

- The Windows binary is unsigned: SmartScreen will warn on first launch.
- The installer has no auto-updater; upgrades overwrite the shipped files while
  keeping `saves/` and `settings.toml` untouched.
- There is no multiplayer or network play.
- The Linux binary requires glibc 2.39 or newer and ALSA (`libasound2`).

## Building from source and further reading

The [README](../../README.md) has the prerequisites and `cargo build --release`
steps. For authoring:

- [Texture and content packs](../TEXTURE-PACKS.md)
- [Worldgen prefabs and villages](../WORLDGEN.md)
- [Save format and release notes](../SAVE-NOTES.md)
- [Creator configuration](../CONFIG.md)
