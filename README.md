# envyctl

[![CI](https://github.com/Unknown2077/envyctl/actions/workflows/ci.yml/badge.svg)](https://github.com/Unknown2077/envyctl/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/envyctl.svg)](https://crates.io/crates/envyctl)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Fast, memory-safe GPU mode switcher for NVIDIA Optimus Linux laptops written in Rust.

`envyctl` switches hybrid Intel/NVIDIA and AMD/NVIDIA laptops between **integrated**, **hybrid**, and **nvidia** graphics modes using a single ~720 KiB binary (~0.7 ms startup) with zero Python or `lspci` runtime dependencies.

> [!CAUTION]
> Mode switches modify system-level modprobe, udev, Xorg, and display manager files and rebuild the initramfs as `root`. Preview changes first with `--dry-run` before applying on a new system.

## Features

- **Zero runtime dependencies**: Single stripped LTO binary linking only `libc` and `libgcc_s`.
- **Direct sysfs PCI discovery**: Scans `/sys/bus/pci/devices` natively, supporting multi-domain PCI addresses (`PCI:bus@domain:dev:func`), VGA (`0x0300`), 3D (`0x0302`), and Display (`0x0380`) controllers, and `boot_vga` priority on multi-GPU systems.
- **Pre-flight validation**: Verifies root privileges, NVIDIA PCI BusID (sysfs or cache), integrated GPU vendor, and display manager before modifying any system file.
- **Atomic writes & transactional rollback**: Writes files via `O_CREAT | O_EXCL` (`0600`) temp files + `fsync` + `rename` with native Unix permissions; restores previous files, symlinks, and directories if any write or initramfs rebuild fails.
- **Safe `--dry-run` preview**: Simulates switches, cache operations, and resets without root privileges or disk mutations.
- **Hardened privileged execution**: Resolves system tools exclusively from trusted directories (`/usr/sbin`, `/usr/bin`, `/sbin`, `/bin`), scrubs risky environment variables (`BASH_ENV`, `ENV`, `CDPATH`, `SHELLOPTS`, `PS4`, `LD_PRELOAD`, `LD_LIBRARY_PATH`), uses `O_NOFOLLOW | O_NONBLOCK` bounded reads, and POSIX single-quotes `xrandr` provider names in root-executed display manager scripts.

## Graphics Modes

| Mode | Behavior | Key Managed Files |
| --- | --- | --- |
| `integrated` | Disables and powers off the NVIDIA dGPU for maximum battery life | `/etc/modprobe.d/blacklist-nvidia.conf`, `/etc/udev/rules.d/50-remove-nvidia.rules` |
| `hybrid` | Uses the iGPU by default with PRIME render offload to NVIDIA (optional `--rtd3` runtime D3 power management) | `/etc/modprobe.d/nvidia.conf`, `/etc/udev/rules.d/80-nvidia-pm.rules` (with `--rtd3`) |
| `nvidia` | Runs display output primarily through the NVIDIA dGPU (Xorg + optional `--force-comp`, `--coolbits`, and SDDM/LightDM scripts) | `/etc/X11/xorg.conf`, `/etc/modprobe.d/nvidia.conf`, `/etc/X11/xorg.conf.d/10-nvidia.conf`, DM hooks |

## Supported Distributions & Display Managers

- **Initramfs generators (auto-detected with binary verification)**:
  - Arch Linux / derivatives (`mkinitcpio -P`, automatic fallback to `dracut` if `mkinitcpio` is absent)
  - EndeavourOS (`dracut-rebuild`, fallback to `dracut`)
  - Debian / Ubuntu / derivatives (`update-initramfs -u -k all`, fallback to `dracut`)
  - Fedora / RHEL / openSUSE (`dracut --force --regenerate-all`)
  - Fedora Silverblue / OSTree (`rpm-ostree initramfs --enable --arg=--force`)
  - ALT Linux (`make-initrd`)
- **Display Managers**: `gdm`, `gdm3`, `sddm`, `lightdm` (auto-detected from `/etc/systemd/system/display-manager.service`, or overridden with `--dm`; masked `/dev/null` units and Wayland/TTY setups are handled cleanly).

## Requirements

- **OS**: Linux with `/sys/bus/pci/devices` and NVIDIA Optimus hardware (Intel or AMD iGPU + NVIDIA dGPU)
- **Build**: Rust 1.88+ (edition 2024)

## Installation

### From crates.io

```bash
cargo install envyctl
```

> Since mutating operations run under `sudo` (which uses a restricted `PATH`), install the binary system-wide if you want `sudo envyctl` to resolve directly:
>
> ```bash
> sudo install -Dm755 "$(command -v envyctl)" /usr/local/bin/envyctl
> ```

### From source

```bash
git clone https://github.com/Unknown2077/envyctl.git
cd envyctl
cargo test
cargo build --release
sudo install -Dm755 target/release/envyctl /usr/local/bin/envyctl
```

## Quick Start

```bash
# Check the current graphics mode (no root required)
envyctl -q

# Preview changes safely without root or modifying disk
envyctl -s integrated --dry-run
envyctl -s hybrid --rtd3 2 --dry-run --verbose
envyctl -s nvidia --force-comp --coolbits 28 --dry-run --verbose

# Apply a mode switch (reboot afterward for kernel/Xorg changes to take effect)
sudo envyctl -s integrated
sudo envyctl -s hybrid --rtd3
sudo envyctl -s nvidia --dm sddm --force-comp --coolbits

# Revert all managed configs and cache
sudo envyctl --reset
```

## CLI Reference

| Option | Description |
| --- | --- |
| `-h`, `--help` | Show help text and exit |
| `-v`, `--version` | Show version and exit |
| `-q`, `--query` | Print current graphics mode (`integrated`, `hybrid`, or `nvidia`) |
| `-s`, `--switch <MODE>` | Switch mode (`integrated`, `hybrid`, or `nvidia`) |
| `--dm <DISPLAY_MANAGER>` | Manually specify Display Manager for `nvidia` mode (`gdm`, `gdm3`, `sddm`, `lightdm`) |
| `--force-comp` | Enable `ForceCompositionPipeline` in `nvidia` mode |
| `--coolbits [VALUE]` | Enable `Coolbits` in `nvidia` mode (default if value omitted: `28`) |
| `--rtd3 [VALUE]` | Configure PCIe Runtime D3 power management in `hybrid` mode (`0..=3`, default: `2`) |
| `--use-nvidia-current` | Use `nvidia-current` / `nvidia-current-drm` module names (`hybrid` / `nvidia` modes) |
| `--reset-sddm` | Restore default `/usr/share/sddm/scripts/Xsetup` and remove stale `Xsetup.bak` |
| `--reset` | Remove all managed configs, restore `Xsetup.bak`, delete cache, and rebuild initramfs |
| `--cache-create` | Write `/var/cache/envycontrol/cache.json` (requires `hybrid` mode) |
| `--cache-delete` | Delete `/var/cache/envycontrol/cache.json` and remove empty cache directory |
| `--cache-query` | Print contents of `/var/cache/envycontrol/cache.json` |
| `--dry-run` | Preview file and command operations without modifying the system (works without root) |
| `--verbose` | Print generated file contents and live subprocess output |

## Managed Files

| Path | Purpose |
| --- | --- |
| `/var/cache/envycontrol/cache.json` | Cached NVIDIA PCI BusID (enables switching `integrated` -> `nvidia` directly) |
| `/etc/modprobe.d/blacklist-nvidia.conf` | Blacklists `nouveau`, `nvidia*`, and `i2c_nvidia_gpu` (`integrated`) |
| `/etc/udev/rules.d/50-remove-nvidia.rules` | Removes NVIDIA PCI functions on boot (`integrated`) |
| `/etc/modprobe.d/nvidia.conf` | Enables `nvidia-drm modeset=1`, PAT, and optional RTD3 (`hybrid`, `nvidia`) |
| `/etc/udev/rules.d/80-nvidia-pm.rules` | Runtime PCI power management rules (`hybrid --rtd3`) |
| `/etc/X11/xorg.conf` | Primary NVIDIA Xorg configuration (`nvidia`) |
| `/etc/X11/xorg.conf.d/10-nvidia.conf` | Optional `ForceCompositionPipeline` / `Coolbits` OutputClass (`nvidia`) |
| `/usr/share/sddm/scripts/Xsetup` (+ `.bak`) | SDDM PRIME output script and original backup (`nvidia` + SDDM) |
| `/etc/lightdm/nvidia.sh` & `20-nvidia.conf` | LightDM PRIME display-setup script and seat config (`nvidia` + LightDM) |

Legacy paths (`/etc/X11/xorg.conf.d/90-nvidia.conf`, `/lib/udev/rules.d/50-remove-nvidia.rules`, `/lib/udev/rules.d/80-nvidia-pm.rules`) are also cleaned automatically during switches and `--reset`.

## Development & Verification

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cargo build --release --locked
```

## License

MIT — see [LICENSE](LICENSE). Originally inspired by [`bayasdev/envycontrol`](https://github.com/bayasdev/envycontrol).
