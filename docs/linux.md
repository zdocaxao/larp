# Running larp on Linux (Proton / Wine)

`larp.exe` compiles on Linux as a Windows `x86_64-pc-windows-msvc` binary via `cargo-xwin`, then runs through `umu-launcher` and Steam Proton (`vkd3d-proton`).

## Proprietary and Copyrighted Files

This repository contains **zero** game files, Windows system DLLs, MSVC/Windows SDK redistributables, or GPU vendor binaries. You must supply your own:

- **Game files**: your own Xbox Series title directory (for example, `game_scarlett_master.exe` and its archives).
- **Proton**: installed locally through Steam (`Proton - Experimental` recommended).
- **Windows cross-compilation SDK**: downloaded locally at build time by `cargo-xwin` into your user cache (never committed to the repo).
- **Native `d3dcompiler_47.dll`**: fetched locally into your Proton prefix at setup time via `winetricks` (`linux/setup.sh`). If winetricks installs the known 2013 version, setup upgrades its 64-bit DLL from Microsoft's Windows SDK because it cannot compile shader model 5.1.
- **Optional NVIDIA DLSS / AMD FSR DLLs**: `nvngx_dlssg.dll` / `nvngx_dlssd.dll` come from your installed NVIDIA driver's Wine directory, while `nvngx_dlss.dll` (or AMD FidelityFX DLLs) must be supplied from your own game or SDK copy.

Runtime caches, saves, logs, and the Proton prefix are always kept outside the repository because of `.larp-root` (`~/.local/share/larp` and `~/.cache/larp` by default, or `LARP_HOME` if configured).

---

## Requirements

### Nix / NixOS (`devenv`, `direnv`, or `nix develop`)

The included [devenv.nix](../devenv.nix), [devenv.yaml](../devenv.yaml), [.envrc](../.envrc), and [flake.nix](../flake.nix) provide every non-Rust build and runtime dependency (`cargo-xwin`, unwrapped `clang-cl`, `lld-link`, `dxc`, `umu-run`, `winetricks`, `cabextract`, `shellcheck`). You only need `rustup` with the toolchain from [rust-toolchain.toml](../rust-toolchain.toml) and `x86_64-pc-windows-msvc`:

```bash
rustup toolchain install 1.98.1 --profile minimal --target x86_64-pc-windows-msvc
```

Choose whichever workflow you prefer:

- **`devenv`**: run `devenv shell` in the repository root, or invoke the bundled commands (`larp-build`, `larp-setup`, `larp-run`, `larp-check`).
- **`direnv`**: run `direnv allow` once so entering the repository directory loads `devenv` automatically (falling back to `use flake` when `devenv` is not installed).
- **`nix develop` / scripts directly**: the scripts under `linux/` automatically enter `nix develop` when `nix` is installed, the checkout has a `flake.nix` and any tool is missing (set `LARP_NO_NIX_AUTO=1` to disable). They keep a copy of `flake.nix` and `flake.lock` in `nix-flake/<hash>/` under the cache directory (`LARP_LINUX_CACHE`; by default `~/.cache/larp`, or `$LARP_HOME/cache` when `LARP_HOME` is set) and start the shell from that copy.

### Arch / Fedora / Debian & Ubuntu

Install the cross-compile and Proton runtime dependencies with your package manager:

- **Arch Linux**: `pacman -S clang lld llvm cargo-xwin directx-shader-compiler umu-launcher winetricks cabextract`
- **Fedora**: `dnf install clang lld llvm cargo-xwin directx-shader-compiler umu-launcher winetricks cabextract`
- **Debian / Ubuntu**: install `clang`, `lld`, `llvm`, `winetricks`, `cabextract`, `umu-launcher` (or Steam runtime), `cargo install cargo-xwin`, and `dxc` from the DirectXShaderCompiler releases.
- **All distros**: install the pinned Rust target via `rustup toolchain install 1.98.1 --profile minimal --target x86_64-pc-windows-msvc`.

Install **Proton - Experimental** through Steam (or set `PROTONPATH=/path/to/proton`). On X11/Wayland multi-GPU systems (e.g., Intel/AMD iGPU + discrete NVIDIA), ensure Vulkan ICDs are installed for your discrete GPU.

---

## Quickstart

1. **Cross-compile `larp.exe` and replacement DXIL shaders:**

   ```bash
   ./linux/build.sh --install-toolchain
   ```

   Pass `--diag` for diagnostics builds or `--tracy` for Tracy builds.

2. **Prepare runtime directories, Proton prefix, native `d3dcompiler_47.dll`, and NVIDIA DLSS links:**

   ```bash
   ./linux/setup.sh
   ```

   If using NVIDIA DLSS upscaling, pass `--dlss-dir /path/to/folder/with/nvngx_dlss.dll` (or copy `nvngx_dlss.dll` into `~/.local/share/larp/dlss/`). Run `./linux/setup.sh --check` at any time for a read-only status summary.

3. **Launch the title:**

   ```bash
   ./linux/run.sh /path/to/game/game_scarlett_master.exe
   ```

   Full output is written to `play.log` inside your data directory and streamed to the terminal (`--no-tail` disables streaming; `--dry-run` skips `--execute`).

---

## Persistent Configuration (`~/.config/larp/linux.env`)

Copy [linux/config.example.env](../linux/config.example.env) to `~/.config/larp/linux.env` to store your local game path, custom data directory (`LARP_HOME`), Proton path, or preferred `LARP_*` defaults without modifying tracked files:

```bash
mkdir -p ~/.config/larp
cp linux/config.example.env ~/.config/larp/linux.env
```

Once configured, you can start the game simply with:

```bash
./linux/run.sh
```

`linux/run.sh` automatically exposes non-standard directories (and any resolved symlink targets, such as external DLSS DLLs) to Proton's `steamrt4` container via `PRESSURE_VESSEL_FILESYSTEMS_RW`.

`options.ini` in the package folder is read only by the Windows launchers (`series-x.cmd` / `series-s.cmd`, through `bin\launch.ps1`); `linux/run.sh` does not read it, so its `stream_budget` and `frame_rate` have no effect on Linux. Set the streaming budget in `F10` → **Memory** → **Memory budgets** → **Streaming budget** (a tab of the new menu look: `F10` → Picture → **Menu style** → new), or pass it to `larp.exe` after `--`, as `./linux/run.sh -- --stream-budget 3000`; either takes effect at the next start. The frame rate is `LARP_FRAME_RATE` in `linux.env` (default `60`).

The [environment-variable reference](environment-variables.md) lists accepted values. Use `LARP_RESOLUTION=720p` for 1280×720 output, quote values with spaces such as `LARP_UPSCALER_SCALE="ultra performance"`, use `LARP_FRAME_GENERATION=off` to disable generated frames, and use `LARP_TEXTURE_DETAIL=2` for two levels down. `--print-env` shows what the launcher passes. Check the startup settings summary and the warning for rejected overrides in `play.log` to see what the application used.

---

## GPU & Driver Notes

Choose the upscaler and its mode in F10 or `settings.ini`. With no saved choice, larp selects DLSS or FSR when available and uses Performance mode. Setting `LARP_UPSCALER` or `LARP_UPSCALER_SCALE` explicitly overrides the corresponding setting and locks its F10 row.

### NVIDIA

- Enables `PROTON_FORCE_NVAPI=1`, `VKD3D_FILTER_DEVICE_NAME=NVIDIA`, `DXVK_FILTER_DEVICE_NAME=NVIDIA`, and persistent NVIDIA GL/Vulkan shader caches outside the repo.
- Sets `LARP_DLSS_PATH` and enables `LARP_REFLEX=boost` when `nvngx_dlss.dll` is present, plus `LARP_FRAME_GENERATION=2x` when `nvngx_dlssg.dll` is linked. The frame generator is deliberately left unnamed: DLSS frame generation needs an RTX 40 or newer card (NGX answers `0xBAD00001` `FeatureNotSupported` on RTX 20/30), and a generator named there is never replaced when it fails, so naming DLSS's leaves frame generation off for the whole run. Unnamed, DLSS's generates where it can and FSR's where it cannot; set `LARP_FRAME_GENERATOR` to pin one.
- `VKD3D_CONFIG=pipeline_library_app_cache` keeps compiled pipelines in `larp`'s own disk cache instead of duplicating them in `vkd3d-proton.cache`.

### AMD

- Defaults `AMD_VULKAN_ICD=RADV`.
- `linux/setup.sh` fetches AMD's signed FidelityFX DLLs (SDK v2.4.0: loader, FSR 4 upscaler, frame generation; SHA-256 checked) into `~/.local/share/larp/fsr/` (`--skip-fsr` to skip; a failed download only warns and leaves FSR off). A release package already ships them in `bin/fsr`: nothing is fetched and that folder is used. `linux/run.sh` then sets `LARP_FSR_PATH` to that folder so larp can find FSR. A `LARP_FSR_PATH` of your own (a `Z:\...` Windows path) takes precedence.
- FSR 4 itself (not 3.1) and its ML frame generation need a Proton that reads `PROTON_FSR4_UPGRADE` and ships an `amdxc64.dll` exporting `UpdateFfxApiProviderEx` (GE-Proton 11, proton-cachyos). On AMD, when `PROTONPATH` is unset, the scripts pick the newest such Proton before Proton Experimental (which runs FSR 3.1 only) and `linux/run.sh` sets `PROTON_FSR4_UPGRADE=1`. The log's `runs=` on the `FSR: the title's upscaler context made` line says which version runs. Keep that Proton recent: GE-Proton 11-3 (July 2026) crashed RADV 26.2 in `vkCreateComputePipelines` right after host ray tracing started; GE-Proton 11-16 runs. `linux/tests/proton-selection.sh` tests this choice on fake Proton trees (no Steam or GPU needed); `larp-check` runs it. Frame generation: `LARP_FRAME_GENERATION=2x` with `LARP_FRAME_GENERATOR=fsr`.
- `LARP_AMD_GLASS_PREPASS=1` by default: the breakable-glass prepass is left out only for AMD's Windows compiler (`amdxc64`), which RADV is not.

### AMD BC-250 (UMA override)

A [reported BC-250 system](https://github.com/larpcity/larp/issues/4291) exposes its 15.2 GiB of unified RAM as a 3.50 GiB host-visible heap plus a 7 GiB device-local heap over the same physical memory. Under Proton, vkd3d reports that 7 GiB as `DedicatedVideoMemory`, which fails the layer's APU heuristic (its `<= 4 GiB` dedicated-memory test, alongside a shared-memory test, does not pass), so the log says `uma=false source="d3d12-arch1"` and the APU is budgeted like a discrete card. If the BC-250 is your GPU, force the override in `~/.config/larp/linux.env`:

```bash
LARP_UMA="1"
```

Then start a run and look for `uma=true` and `source="env"` on the `host device: memory architecture` line in `play.log`. Unset `LARP_UMA` in `~/.config/larp/linux.env` and the launch environment to restore auto-detection; `LARP_UMA="0"` instead forces discrete mode. Whether this prevents paging or OOM kills is unverified.

---

## Screen Blanking

Gamepad input is not X or Wayland input, so the screensaver, DPMS or the desktop's idle timer can blank the screen in the middle of a game. While the game runs, `linux/run.sh` keeps it awake and leaves your settings as they were afterwards:

- **GNOME and KDE (Wayland or X11)**: holds a session inhibitor with `gnome-session-inhibit` or `kde-inhibit` (from `gnome-session` / `kde-cli-tools`) when it is installed; without it, or if it exits at once, the launcher says so. On KDE the launcher runs `kde-inhibit --power --screenSaver`, which asks Plasma to inhibit power management and the screensaver; whether this holds off the screensaver and suspend on Plasma 5.27 and 6 is not yet verified. To check, set short screen-lock and suspend timeouts, start the game, play with only a gamepad past both, and see whether the screen stays on and the machine stays awake.
- **COSMIC**: its idle daemon (`cosmic-idle`) reads only `org.freedesktop.ScreenSaver`, not logind's idle inhibitors, so the launcher holds an inhibitor there with `linux/screensaver-inhibit.py`. That needs `python3` with PyGObject (`python-gobject` on Arch, `python3-gi` on Debian and Ubuntu, `python3-gobject` on Fedora); without it, or if it exits at once, the launcher says so. COSMIC drops the inhibitor as soon as the helper exits, also when the launcher is killed.
- **X11 without a session inhibitor**: switches off the X server's screensaver and DPMS with `xset`, then restores the timeout and cycle that `xset q` reported (and re-enables DPMS only if it was enabled). This covers window managers without a desktop environment, but not idle daemons such as `xscreensaver`, `xautolock` or `xidlehook`, which keep their own timers. If the launcher is killed with `SIGKILL`, the next launch on that display restores the old settings (saved in `$XDG_RUNTIME_DIR`), also with `LARP_LINUX_INHIBIT_IDLE=0`; to restore the defaults by hand, run `xset s default +dpms`.
- gamescope (Steam Deck Game Mode) is left alone. Other Wayland compositors are not handled yet.

Set `LARP_LINUX_INHIBIT_IDLE=0` (environment or `linux.env`) to turn this off.

---

## First-Run Shader Pre-Warming & Controls

- **Two-stage pipeline pre-warming**: on a cold first launch, `larp` pre-warms roughly `~60,000` startup pipelines while holding title input on the landing screen (`Compiling pipelines` bar at the top). Press **Cross (`X`) / `A` / `Enter`** after input unlocks to start loading, which triggers a second render-phase batch (`~23,500` pipelines). In one test on an NVIDIA L4 with Proton Experimental, the cold launch took more than ten minutes to reach the game world. Both batches cache to disk for fast subsequent launches.
- **Overlays & windowing**:
  - `F9`: Toggle performance overlay.
  - `F10`: Toggle live `larp` settings menu (writes to `settings.ini`).
  - `Alt+Enter`: Toggle borderless fullscreen (`LARP_DISPLAY_MODE=borderless` can also be used safely at startup).
- **Controllers & KB+M**: DualSense/DualShock 4 controllers work natively over Bluetooth/USB HID; once a controller button is pressed, keyboard-to-pad fallback steps aside automatically. Button icons follow the last device used, so a controller that connects after launch gets its icons once one of its buttons is pressed (a pad read through SDL shows Xbox icons; see [Controls & Input](controls-and-input.md)). To keep one style instead, set `LARP_PROMPTS=xbox` or `LARP_PROMPTS=playstation` in `~/.config/larp/linux.env` before starting the game.

---

## Troubleshooting

After reproducing a problem, run `./linux/run.sh --zip-logs` with the same Linux configuration as the game. It collects the configured play log, settings, per-title crash logs, and `stalls.log` from `LARP_DATA_DIR` if the GPU stall reporter wrote it. Review the archive before sharing it.

If you run `larp.exe zip-logs` directly, set `LARP_DATA_DIR` to the same Wine path used during play to include that run’s `stalls.log`. The GPU stall reporter writes this file only when the variable is set. The launcher exports it for both play and collection.

- **NVIDIA clothing stretches into flickering spikes.** Try prefixing your usual `./linux/run.sh` command with `VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains` for one run. If you already disable other extensions, keep those entries and add `VK_NV_raw_access_chains` to the list. On an RTX 5090 with `v1.3.1-linux-rc.3`, the spikes returned when the extension was re-enabled and disappeared again when disabled. [Same-scene comparisons in #4615](https://github.com/larpcity/larp/issues/4615#issuecomment-7580666968)
- **NVIDIA hang when changing graphics settings with MVFG 2x**. If the game hangs when you change global illumination in the world, start a fresh run with `LARP_FRAME_GENERATION=off` before your usual `./linux/run.sh` command. On v1.3.0-linux, an RTX 3060 12 GB using GE-Proton 11-16 kept rendering after lowering global illumination, both on its own and after lowering sun shadows. [Reporter’s two retests](https://github.com/larpcity/larp/issues/4761#issuecomment-7562090225)
- **Host ray tracing disabled / shader compile errors**: run `./linux/setup.sh` to install the native Microsoft `d3dcompiler_47.dll`. Wine's builtin may fail on `RWByteAddressBuffer::Load4`; the old 2013 Microsoft DLL can instead fail with `X3506: unrecognized compiler target 'cs_5_1'` or `vs_5_1`. Setup recognizes that exact old version and upgrades it to Windows SDK 10.0.28000.2705, saving the original as `d3dcompiler_47.dll.old-2013`. Other native DLL versions are left untouched. Check `play.log` for `host ray tracing: on` after starting the game; DLL presence alone does not confirm shader compilation.
- **`int3` / `0x80000003` crash at startup with custom resolution**: leave `LARP_RESOLUTION` unset on Series X builds. The title allocates a fixed 64 MiB 4K backbuffer arena and asserts if lower resolutions leave too much of that arena unused; `larp` scales the window automatically.
- **Blank/frozen window under X11 compositors (`picom`, etc.) or tiling WMs**: toggle fullscreen with your window manager or `Alt+Enter` so the compositor unredirects the swap chain window.
- **NVIDIA: the same long stalls every session although larp's pipelines load from its cache** (#1841): `linux/run.sh` turns on the NVIDIA driver's own shader disk cache in `$LARP_LINUX_CACHE/gl-shader-cache` (with `__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1`). If `play.log` shows the pipeline blobs loading with nothing refused or missing, but stalls of several seconds come back at the same places every session, check that cache: when its index files (`*.toc`) stop changing after a session while its data file keeps growing, the driver writes new shaders without indexing them and compiles them again next time. Quit larp, move the `gl-shader-cache` folder aside (or delete it) and start again; the driver rebuilds it during the next session. One report went from stalls of up to 90 s to a longest stall of 3.5 s after doing this.
- **No picture at all, then a crash at `+0x2215c35` after 20 to 30 s (frame 0)** (#4000): seen on one NVIDIA machine with Proton Experimental `experimental-11.0-20261123b`, with fresh prefixes and empty caches, where GE-Proton 11-17 presents. `play.log` has `stall: no frame begun for 20 s (frame 1)` and no `swap chain: presenting` line. The cause is not known yet; `linux/run.sh` prints a note after such a run and names an installed GE-Proton 11-16+ to try (`PROTONPATH=/path/to/GE-Proton11-17 ./linux/run.sh ...`).
- **Debugging stalls or black frames**: launch with `LARP_STALL_S=5` (dumps all thread stacks on stalls) or `LARP_CAPTURE=/tmp/larp-capture` (saves presented PNGs), e.g. `LARP_STALL_S=5 ./linux/run.sh`.
