//! vmyard: lightweight KVM/libvirt manager.
#![forbid(unsafe_code)]

mod backup;
mod config;
mod control;
mod create;
mod doctor;
mod guest;
mod manage;
mod net;
mod preset;
mod snap;
mod storage;
mod sys;
mod tui;
mod usage;
mod virsh;
mod vm;
mod xmledit;

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use virsh::Virsh;

/// Lightweight KVM/libvirt manager.
#[derive(Parser)]
#[command(name = "vmyard", version, about)]
struct Cli {
    /// libvirt connection [default: config file, else system]
    #[arg(long, value_enum, global = true)]
    uri: Option<Uri>,

    /// Show what would run; change nothing
    #[arg(long, global = true)]
    dry_run: bool,

    /// Answer yes to "are you sure" questions
    #[arg(long, short = 'y', global = true)]
    yes: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check KVM, libvirt, tools and disk space (read-only)
    Doctor,
    /// List all VMs with state, CPUs, memory, autostart
    List,
    /// Show one VM: state, IP, disks, snapshots
    Info {
        /// VM name
        name: String,
    },
    /// Start a VM
    Start {
        /// VM name
        name: String,
    },
    /// Ask a VM to shut down (ACPI)
    Stop {
        /// VM name
        name: String,
        /// Wait up to this many seconds for "shut off" (0 = do not wait) [default: config, else 60]
        #[arg(long)]
        wait: Option<u64>,
    },
    /// Hard power off (asks first)
    ForceOff {
        /// VM name
        name: String,
    },
    /// Pause a running VM
    Pause {
        /// VM name
        name: String,
    },
    /// Resume a paused VM
    Resume {
        /// VM name
        name: String,
    },
    /// Serial console in this terminal (leave with Ctrl+])
    Console {
        /// VM name
        name: String,
    },
    /// Snapshots: list, create, revert, delete
    #[command(subcommand)]
    Snap(SnapCmd),
    /// Base images in a storage pool
    #[command(subcommand)]
    Image(ImageCmd),
    /// VM presets in ~/.config/vmyard/presets/
    #[command(subcommand)]
    Preset(PresetCmd),
    /// Make a new VM from a preset (cloud image + cloud-init)
    Create {
        /// Name for the new VM
        name: String,
        /// Preset name (see: vmyard preset list)
        #[arg(long)]
        preset: String,
    },
    /// Backups: create, list, verify
    #[command(subcommand)]
    Backup(BackupCmd),
    /// Make a new VM from a backup folder (checks every sha256 first)
    Restore {
        /// Backup folder (holds manifest.toml)
        folder: PathBuf,
        /// Name of the new VM
        #[arg(long)]
        name: String,
        /// Pool for the new disks [default: config, else "default"]
        #[arg(long)]
        pool: Option<String>,
        /// Start the VM after restore
        #[arg(long)]
        start: bool,
        /// Always give new MAC addresses (default: keep them if no other VM uses them)
        #[arg(long)]
        new_mac: bool,
    },
    /// Print the VM's IPv4 address
    Ip {
        /// VM name
        vm: String,
        /// Wait up to this many seconds for a DHCP lease
        #[arg(long, default_value_t = 0)]
        wait: u64,
    },
    /// Log in to the VM (vmyard's own SSH key)
    Ssh {
        /// VM name
        vm: String,
        #[command(flatten)]
        g: GuestOpts,
    },
    /// Run one command in the VM; exit code is the command's
    Run {
        /// VM name
        vm: String,
        #[command(flatten)]
        g: GuestOpts,
        /// The command, after --
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Copy a local file or folder into the VM
    CopyIn {
        /// VM name
        vm: String,
        /// Local file or folder
        local: PathBuf,
        /// Path in the VM (relative = from the login user's home)
        remote: String,
        #[command(flatten)]
        g: GuestOpts,
    },
    /// Copy a file or folder from the VM to this PC
    CopyOut {
        /// VM name
        vm: String,
        /// File or folder in the VM
        remote: String,
        /// Where to put it on this PC
        local: PathBuf,
        #[command(flatten)]
        g: GuestOpts,
    },
    /// Change CPUs, memory, autostart, guest user, disk size
    Edit {
        /// VM name
        vm: String,
        /// Number of CPUs (1-512)
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory in MiB (256-4194304)
        #[arg(long)]
        memory_mib: Option<u32>,
        /// Start the VM when the host boots
        #[arg(long, value_enum)]
        autostart: Option<OnOff>,
        /// Login user for ssh/run/copy
        #[arg(long)]
        guest_user: Option<String>,
        /// Grow a disk: TARGET=GiB (VM must be off), e.g. vda=40
        #[arg(long = "disk")]
        disks: Vec<String>,
    },
    /// Delete a VM and the disks only it uses (asks first)
    Delete {
        /// VM name
        vm: String,
        /// Keep all disk files
        #[arg(long)]
        keep_disks: bool,
        /// Make a backup first
        #[arg(long)]
        backup: bool,
        /// Backup root (with --backup)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// zstd backup (with --backup) [default: config, else off]
        #[arg(long, conflicts_with = "no_zstd")]
        zstd: bool,
        /// No zstd, even if the config turns it on
        #[arg(long)]
        no_zstd: bool,
    },
    /// Full copy of a shut-off VM (virt-clone)
    Clone {
        /// VM to copy (must be shut off)
        vm: String,
        /// Name for the copy
        new: String,
    },
    /// Networks: list, create, start, stop, delete
    #[command(subcommand)]
    Net(NetCmd),
    /// Storage: pools, unused volumes, delete, compact
    #[command(subcommand)]
    Storage(StorageCmd),
    /// Full-screen menu
    Tui,
    /// Settings file ~/.config/vmyard/config.toml
    #[command(subcommand)]
    Config(ConfigCmd),
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Show the settings in use and the file they come from
    Show,
    /// Write an example config file (never overwrites)
    Init,
}

#[derive(clap::Args)]
struct GuestOpts {
    /// Login user (default: the one stored at create)
    #[arg(long)]
    user: Option<String>,
    /// Wait up to this many seconds for IP and SSH (0 = no wait, no port check) [default: config, else 60]
    #[arg(long)]
    wait: Option<u64>,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
enum NetCmd {
    /// List networks and the VMs that use them
    List,
    /// Make and start a network
    Create {
        /// Network name
        name: String,
        /// Private IPv4 range, e.g. 10.77.0.0/24
        #[arg(long)]
        subnet: String,
        /// Network type
        #[arg(long, value_enum, default_value_t = net::Mode::Isolated)]
        mode: net::Mode,
        /// Do not start it at boot
        #[arg(long)]
        no_autostart: bool,
    },
    /// Start a stopped network
    Start {
        /// Network name
        name: String,
    },
    /// Stop a network (asks first)
    Stop {
        /// Network name
        name: String,
    },
    /// Delete an unused network (asks first)
    Delete {
        /// Network name
        name: String,
    },
}

#[derive(Subcommand)]
enum StorageCmd {
    /// List storage pools with size and free space
    Pools,
    /// Volumes no VM uses
    Orphans,
    /// Delete an unused volume (asks first)
    Delete {
        /// Storage pool
        pool: String,
        /// Volume name (see: vmyard storage orphans)
        vol: String,
    },
    /// Shrink a qcow2 volume's used space (VM off, asks first)
    Compact {
        /// Storage pool
        pool: String,
        /// qcow2 volume name
        vol: String,
    },
}

#[derive(Subcommand)]
enum BackupCmd {
    /// Back up a VM: config, disks, base images, sha256 manifest
    Create {
        /// VM name
        vm: String,
        /// Backup root folder [default: config, else ~/vmyard-backups]
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Compress disk files with zstd [default: config, else off]
        #[arg(long, conflicts_with = "no_zstd")]
        zstd: bool,
        /// No zstd, even if the config turns it on
        #[arg(long)]
        no_zstd: bool,
    },
    /// List backups in the backup root
    List {
        /// Backup root folder [default: config, else ~/vmyard-backups]
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Check size and sha256 of every file in a backup folder
    Verify {
        /// Backup folder (holds manifest.toml)
        folder: PathBuf,
    },
}

#[derive(Subcommand)]
enum SnapCmd {
    /// List snapshots of a VM
    List {
        /// VM name
        vm: String,
    },
    /// Make a snapshot
    Create {
        /// VM name
        vm: String,
        /// Snapshot name
        snap: String,
        /// Short note shown by snap list
        #[arg(long)]
        description: Option<String>,
    },
    /// Go back to a snapshot (asks first)
    Revert {
        /// VM name
        vm: String,
        /// Snapshot name
        snap: String,
    },
    /// Delete a snapshot (asks first)
    Delete {
        /// VM name
        vm: String,
        /// Snapshot name
        snap: String,
    },
}

#[derive(Subcommand)]
enum ImageCmd {
    /// List volumes in a pool
    List {
        /// Storage pool [default: config, else "default"]
        #[arg(long)]
        pool: Option<String>,
    },
    /// Copy a local qcow2 file into a pool
    Import {
        /// Disk image file (qcow2 or raw)
        file: PathBuf,
        /// Volume name, must end in .qcow2
        #[arg(long)]
        name: String,
        /// Storage pool [default: config, else "default"]
        #[arg(long)]
        pool: Option<String>,
    },
}

#[derive(Subcommand)]
enum PresetCmd {
    /// List presets
    List,
    /// Write the example preset (arch-cloud)
    Init,
}

/// Only these two URIs are allowed, so no user text reaches virsh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Uri {
    /// qemu:///system (needs libvirt group)
    System,
    /// qemu:///session (per user)
    Session,
}

impl Uri {
    pub fn as_str(self) -> &'static str {
        match self {
            Uri::System => "qemu:///system",
            Uri::Session => "qemu:///session",
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let cfg = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: config: {e}");
            std::process::exit(2);
        }
    };
    let uri = cli.uri.unwrap_or(cfg.uri);
    let v = Virsh::dry(uri, cli.dry_run);
    let y = cli.yes;
    // Flag > config > built-in default.
    let dir_or = |d: Option<PathBuf>| d.or_else(|| cfg.backup_dir.clone());
    let zstd_or = |on: bool, off: bool| on || (cfg.backup_zstd && !off);
    let pool_or = |p: Option<String>| p.unwrap_or_else(|| cfg.pool.clone());
    let gwait = |w: Option<u64>| w.unwrap_or(cfg.guest_wait);
    let code = match cli.cmd {
        Cmd::Doctor => doctor::run(uri),
        Cmd::List => vm::list(uri),
        Cmd::Info { name } => vm::info(uri, &name),
        Cmd::Start { name } => control::start(&v, &name),
        Cmd::Stop { name, wait } => {
            let wait = wait.unwrap_or(cfg.stop_wait);
            control::stop(&v, &name, if cli.dry_run { 0 } else { wait })
        }
        Cmd::ForceOff { name } => control::force_off(&v, &name, y),
        Cmd::Pause { name } => control::pause(&v, &name),
        Cmd::Resume { name } => control::resume(&v, &name),
        Cmd::Console { name } => control::console(&v, &name),
        Cmd::Snap(c) => match c {
            SnapCmd::List { vm } => snap::list(&v, &vm),
            SnapCmd::Create {
                vm,
                snap,
                description,
            } => snap::create(&v, &vm, &snap, description.as_deref()),
            SnapCmd::Revert { vm, snap } => snap::revert(&v, &vm, &snap, y),
            SnapCmd::Delete { vm, snap } => snap::delete(&v, &vm, &snap, y),
        },
        Cmd::Image(c) => match c {
            ImageCmd::List { pool } => create::image_list(&v, &pool_or(pool)),
            ImageCmd::Import { file, name, pool } => {
                create::image_import(&v, &file, &name, &pool_or(pool))
            }
        },
        Cmd::Preset(c) => match c {
            PresetCmd::List => preset::cmd_list(),
            PresetCmd::Init => preset::cmd_init(),
        },
        Cmd::Create { name, preset } => create::create(&v, &name, &preset, cli.dry_run),
        Cmd::Backup(c) => match c {
            BackupCmd::Create {
                vm,
                dir,
                zstd,
                no_zstd,
            } => backup::create(&v, &vm, dir_or(dir).as_deref(), zstd_or(zstd, no_zstd), y),
            BackupCmd::List { dir } => backup::list(dir_or(dir).as_deref()),
            BackupCmd::Verify { folder } => backup::verify(&folder),
        },
        Cmd::Restore {
            folder,
            name,
            pool,
            start,
            new_mac,
        } => backup::restore(&v, &folder, &name, &pool_or(pool), start, new_mac),
        Cmd::Ip { vm, wait } => guest::ip(&v, &vm, wait),
        Cmd::Ssh { vm, g } => guest::ssh(&v, &vm, g.user.as_deref(), gwait(g.wait)),
        Cmd::Run { vm, g, cmd } => guest::run(&v, &vm, g.user.as_deref(), gwait(g.wait), &cmd),
        Cmd::CopyIn {
            vm,
            local,
            remote,
            g,
        } => guest::copy_in(&v, &vm, g.user.as_deref(), gwait(g.wait), &local, &remote),
        Cmd::CopyOut {
            vm,
            remote,
            local,
            g,
        } => guest::copy_out(&v, &vm, g.user.as_deref(), gwait(g.wait), &remote, &local),
        Cmd::Edit {
            vm,
            cpus,
            memory_mib,
            autostart,
            guest_user,
            disks,
        } => manage::edit(
            &v,
            &vm,
            &manage::Edit {
                cpus,
                memory_mib,
                autostart: autostart.map(|a| matches!(a, OnOff::On)),
                guest_user,
                disks,
            },
        ),
        Cmd::Delete {
            vm,
            keep_disks,
            backup,
            dir,
            zstd,
            no_zstd,
        } => manage::delete(
            &v,
            &vm,
            &manage::DeleteOpts {
                keep_disks,
                backup,
                dir: dir_or(dir).as_deref(),
                zstd: zstd_or(zstd, no_zstd),
            },
            y,
        ),
        Cmd::Clone { vm, new } => manage::clone(&v, &vm, &new),
        Cmd::Net(c) => match c {
            NetCmd::List => net::list(&v),
            NetCmd::Create {
                name,
                subnet,
                mode,
                no_autostart,
            } => net::create(&v, &name, &subnet, mode, !no_autostart),
            NetCmd::Start { name } => net::start(&v, &name),
            NetCmd::Stop { name } => net::stop(&v, &name, y),
            NetCmd::Delete { name } => net::delete(&v, &name, y),
        },
        Cmd::Storage(c) => match c {
            StorageCmd::Pools => storage::pools(&v),
            StorageCmd::Orphans => storage::orphans(&v),
            StorageCmd::Delete { pool, vol } => storage::delete(&v, &pool, &vol, y),
            StorageCmd::Compact { pool, vol } => storage::compact(&v, &pool, &vol, y),
        },
        Cmd::Tui => tui::run(uri, &cfg),
        Cmd::Config(c) => match c {
            ConfigCmd::Show => config::cmd_show(&cfg),
            ConfigCmd::Init => config::cmd_init(),
        },
    };
    std::process::exit(code);
}
