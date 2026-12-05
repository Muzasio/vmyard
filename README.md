# vmyard

**A small, fast KVM manager for the terminal: make, copy, back up and test VMs with one command each, no GUI and no root.**

![Status: working](https://img.shields.io/badge/status-working-brightgreen)
![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey)
![Backend: libvirt](https://img.shields.io/badge/backend-libvirt%20%2F%20KVM-informational)
![License: MIT](https://img.shields.io/badge/license-MIT-green)

![vmyard full-screen menu](docs/images/vmyard-tui.png)

## What is vmyard?

Managing KVM VMs from the terminal means long `virsh` and `virt-install` commands, XML editing by hand, and backup scripts that need `sudo`. A test VM also needs a user, an SSH key and a network before you can use it.

vmyard puts all of that behind short commands. It talks to libvirt, so it works next to virt-manager and sees the same VMs.

| Task | Plain libvirt | vmyard |
|---|---|---|
| New VM from a cloud image | virt-install + cloud-init files + SSH key | `vmyard create box --preset arch-cloud` |
| Run a command in it | find the IP, ssh with the right key | `vmyard run box -- uname -a` |
| Full backup with checksums | script + sudo for root-owned disks | `vmyard backup create box --zstd` |
| Throwaway test run | snapshot, test, revert by hand | `snap create`, `run`, `snap revert` |
| Delete a VM safely | check which disks other VMs share | `vmyard delete box` (keeps shared base images) |

## Features

- **Presets:** VM profiles as small TOML files (CPU, memory, disk, image, network, user)
- **Cloud-image create:** user, SSH key and network set up by cloud-init; DHCP works on clones and restores too
- **Guest access:** `ssh`, `run` (exit code passed through), `copy-in`, `copy-out` with vmyard's own SSH key
- **Snapshots:** create, list, revert, delete; good for "clean" test states
- **Backups:** disks, base images and VM config with a sha256 manifest, optional zstd; restore checks every file first
- **Edit, clone, delete:** CPUs, memory, autostart, disk grow; full clone; delete keeps disks other VMs use
- **Networks:** isolated or NAT networks for test labs, with a check that a network is unused before delete
- **Storage:** pools, unused disk images, safe delete, qcow2 compact
- **Health check:** `vmyard doctor` checks KVM, libvirt, tools, group and disk space
- **Full-screen menu:** `vmyard tui` over the same commands and the same safety questions
- **Safe by default:** asks before anything that loses data, `--dry-run` on every command, no shell in between, no `sudo`

## How it works

```mermaid
flowchart LR
    A["vmyard command<br/>or tui"] --> B["checks<br/>names, paths, in-use disks"]
    B --> C["virsh / virt-install /<br/>virt-clone / qemu-img"]
    C --> D["libvirt<br/>qemu:///system or session"]
    D --> E["KVM VMs<br/>disks in storage pools"]
    A --> F["ssh / scp<br/>own key in ~/.config/vmyard"]
    F --> E
```

## Quick start

Requirements: Linux with KVM (`/dev/kvm`), libvirt with a running `libvirtd` (or `virtqemud`), and Rust 1.88 or newer to build.

**1. System packages**

| Distro | Command |
|---|---|
| Arch, CachyOS, Manjaro, EndeavourOS | `sudo pacman -S --needed libvirt qemu-base virt-install dnsmasq openssh zstd rustup` |
| Debian 13+, Ubuntu 24.04+ | `sudo apt install libvirt-daemon-system qemu-system-x86 qemu-utils virtinst openssh-client zstd rustup` |
| Fedora | `sudo dnf install libvirt qemu-kvm qemu-img virt-install openssh-clients zstd rustup` |

Then get a current Rust (skip if `cargo --version` is already 1.88 or newer):

```sh
rustup default stable
```

**2. Let your user manage VMs without `sudo`**

```sh
sudo systemctl enable --now libvirtd
sudo usermod -aG libvirt "$USER"      # log out and in once
sudo virsh net-autostart default
sudo virsh net-start default
```

**3. Get vmyard and build it**

```sh
git clone https://github.com/Muzasio/vmyard.git
cd vmyard
cargo build --release
install -Dm755 target/release/vmyard ~/.local/bin/vmyard
vmyard doctor
```

**4. First VM from a cloud image**

```sh
curl -LO https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2
vmyard image import Arch-Linux-x86_64-cloudimg.qcow2 --name arch-cloud.qcow2
vmyard preset init                     # writes the arch-cloud preset
vmyard create box1 --preset arch-cloud
vmyard run box1 -- uname -a
```

Test-lab loop:

```sh
vmyard stop box1
vmyard snap create box1 clean
vmyard start box1
vmyard copy-in box1 ./my-code code
vmyard run box1 -- sh -c 'cd code && ./run-tests.sh'
vmyard copy-out box1 code/results ./results
vmyard -y force-off box1
vmyard -y snap revert box1 clean
```

### Remove it

```sh
rm -f ~/.local/bin/vmyard
rm -rf ~/.config/vmyard ~/.cache/vmyard
```

Your VMs stay in libvirt. Delete the ones you no longer need first with `vmyard delete NAME`. Backups are in `~/vmyard-backups` unless you chose another folder.

## Settings

Presets live in `~/.config/vmyard/presets/NAME.toml` (folder `700`, files `600`).

| Key | Meaning | Default |
|---|---|---|
| `description` | One line shown by `vmyard preset list` | empty |
| `image` | Base image volume in `pool` (from `vmyard image import`) | required |
| `pool` | libvirt storage pool | `default` |
| `os_variant` | `virt-install --os-variant` value, e.g. `archlinux` | required |
| `vcpus` | CPUs | required |
| `memory_mib` | Memory in MiB | required |
| `disk_gib` | Disk size in GiB | required |
| `network` | libvirt network | `default` |
| `user` | Login user made by cloud-init (sudo, SSH key only) | required |
| `ssh_key` | `auto` (vmyard's own key) or a path to a `.pub` file | `auto` |

Optional settings file `~/.config/vmyard/config.toml` (`vmyard config init` writes one with the defaults, `vmyard config show` prints the values in use). A command-line flag always wins over the file. A file with an unknown key, a bad value, or write access for other users is refused.

| Key | Meaning | Default |
|---|---|---|
| `uri` | `system` or `session` | `system` |
| `backup_dir` | Backup folder, absolute or `~/...` | `~/vmyard-backups` |
| `backup_zstd` | Compress backup disks with zstd (`--no-zstd` turns it off for one run) | `false` |
| `pool` | Pool for `restore` and `image list/import` | `default` |
| `stop_wait` | Seconds `stop` waits for "shut off" (0 to 3600) | `60` |
| `guest_wait` | Seconds `ssh`, `run`, `copy-*` wait for IP and SSH (0 to 3600) | `60` |

| Option or path | Meaning |
|---|---|
| `--uri system` / `--uri session` | libvirt connection |
| `--dry-run` | Show what would run, change nothing |
| `-y`, `--yes` | Answer yes to "are you sure" questions |
| `--wait N` | Seconds to wait, for this run only |
| `~/.config/vmyard/ssh/` | vmyard's SSH key and one `known_hosts` file per VM; `~/.ssh` is never touched |
| `~/vmyard-backups/` | Default backup folder (`backup create --dir` to change) |
| `$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME` | Used instead of `~/.config` and `~/.cache` when set |

## Known limits

- **Cloud images only for `create`.** ISO installs are not automated; import or make those VMs with another tool, then manage them with vmyard.
- **Disk grow does not grow the guest's partition.** cloud-init only runs on the first boot. vmyard prints the `growpart` and resize commands to run.
- **`copy-*` and `run` need SSH in the guest** and a known login user (stored at `create`, or set with `vmyard edit VM --guest-user NAME`).
- **Clones keep the hostname and SSH host keys** of the original VM.
- **`compact` only works on standalone qcow2 volumes** (no base image under it, no overlay on top, no internal snapshots).
- **`--uri session` needs a pool and a bridge.** A user session has no pool and no libvirt network: make a pool (`virsh -c qemu:///session pool-define-as NAME dir --target DIR`, then `pool-start`) and set it as `pool` in the preset. The VM joins the bridge of the system network named in the preset (`default` = `virbr0`), which must be allowed in `/etc/qemu/bridge.conf`.

## Troubleshooting

| Problem | Fix |
|---|---|
| `permission denied` on `qemu:///system` | Add your user to the `libvirt` group and log in again, or use `--uri session` |
| `no guest user stored for VM` | `vmyard edit VM --guest-user NAME`, or pass `--user NAME` |
| `has no IP yet` | The VM is still booting: add `--wait 180`. A VM made by another tool may match its network config to an old MAC address |
| `Permission denied (publickey)` | Wrong user for this VM, or it was made with another SSH key |
| `subnet in use` on `net create` | Another network or your LAN uses that range; pick another private range |
| `still running after 60s` on `stop` | The guest ignored the shutdown request (often right after boot); try again or `vmyard force-off VM` |
| `is in use` on `storage delete` | A VM or an overlay disk needs it; delete those first |
| `pool X is not there or not running` | `vmyard --uri ... storage pools` to see the pools; set `pool` in the preset or the config file |
| `bridge virbr0 is not allowed for user VMs` | Add `allow virbr0` to `/etc/qemu/bridge.conf` (as root) |
| `Cannot access storage file ... cloudinit.iso` on `snap revert` | The snapshot was made before vmyard ejected the setup CD; it cannot be used. Delete it and make a new one |

## Status

**Working**
- Info and health: `list`, `info`, `doctor`
- Control: `start`, `stop`, `force-off`, `pause`, `resume`, `console`
- Snapshots, presets, image import, `create`
- Backup, verify, restore (to a new VM)
- Guest access: `ip`, `ssh`, `run`, `copy-in`, `copy-out`
- `edit`, `clone`, `delete`, networks, storage, full-screen menu

**Tested** on CachyOS (Arch based), kernel 7.3, libvirt 12.9, QEMU/KVM, with Arch Linux cloud images as guests: every command above on throwaway VMs, including backup and restore with zstd, clone with new MAC addresses, isolated networks, and refusals of bad input and in-use disks. On `--uri session`: create, ip, run, copy, snapshot and revert, stop, zstd backup, restore, clone, delete. Every key of the full-screen menu, driven in a scripted terminal. 57 unit tests.

**Not tested yet**
- Other distributions as host, and non-Arch guest images
- `--uri session` with a bridge other than `virbr0`

## License

[MIT](LICENSE)
