use super::*;
use spira_config::build_dir::{self as bd, HolderKind};
use std::os::unix::fs::{symlink, MetadataExt};

const MANAGER: &str = "user.slice/user-1000.slice/user@1000.service";
const DWARF_UNIT: &str = "spira-run-sentinel_2dcall-builder_2d1762500000000_2d0.service";
const SCOPE: &str = "tmux-spawn-abc.scope";

const MOUNTINFO: &str = "\
25 1 252:0 / / rw,relatime shared:1 - ext4 /dev/mapper/vg-lv rw
30 25 8:17 / srv/ssd-a rw,relatime shared:5 - ext4 /dev/sdb1 rw
31 25 8:33 / srv/ssd-b rw,relatime shared:6 - ext4 /dev/sdc1 rw
32 25 8:33 /worktree h/x/run/worktree rw,relatime shared:6 - ext4 /dev/sdc1 rw
33 25 8:17 /run h/x/run rw,relatime shared:5 - ext4 /dev/sdb1 rw
34 25 0:27 / /proc rw - proc proc rw
";

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A fake `/sys`: sdb (8:16) with sdb1 (8:17), sdc (8:32) with sdc1 (8:33), and dm-0 (252:0).
fn plant_sys(sys: &Path) {
    for (disk, dmaj, part, pmaj) in [
        ("sdb", "8:16", "sdb1", "8:17"),
        ("sdc", "8:32", "sdc1", "8:33"),
    ] {
        let d = sys.join("devices/pci0/block").join(disk);
        write(&d.join("dev"), &format!("{dmaj}\n"));
        write(&d.join(part).join("dev"), &format!("{pmaj}\n"));
        write(&d.join(part).join("partition"), "1\n");
        std::fs::create_dir_all(sys.join("dev/block")).unwrap();
        symlink(
            format!("../../devices/pci0/block/{disk}"),
            sys.join("dev/block").join(dmaj),
        )
        .unwrap();
        symlink(
            format!("../../devices/pci0/block/{disk}/{part}"),
            sys.join("dev/block").join(pmaj),
        )
        .unwrap();
    }
    let dm = sys.join("devices/virtual/block/dm-0");
    write(&dm.join("dev"), "252:0\n");
    symlink(
        "../../devices/virtual/block/dm-0",
        sys.join("dev/block/252:0"),
    )
    .unwrap();
}

struct Fixture {
    _dir: testkit::TempDir,
    roots: Roots,
    worktree: PathBuf,
    build: PathBuf,
    hand: PathBuf,
    hand_build: PathBuf,
    /// The leases held; dropping one releases its lock.
    leases: Vec<bd::Lease>,
}

impl Fixture {
    /// A lease of `kind` held by the test on its own descriptor, its holder file naming `cgroup`.
    fn hold(&mut self, kind: HolderKind, who: &str, cgroup: &str, tree: &Path) -> PathBuf {
        let mut lease = bd::lease_for(&self.roots.bases, who, "spira", 64, kind).unwrap();
        lease.note_holder_cgroup(cgroup);
        lease.note_tree_path(tree);
        let dir = lease.dir().to_path_buf();
        self.leases.push(lease);
        dir
    }
}

fn fixture() -> Fixture {
    let dir = testkit::TempDir::new("runtime-usage");
    let root = dir.path().to_path_buf();
    let roots = Roots {
        cgroup: root.join("cg"),
        proc_dir: root.join("proc"),
        sys: root.join("sys"),
        run_dir: root.join("run"),
        bases: vec![root.join("builds")],
        tmp: root.join("tmp"),
    };
    plant_sys(&roots.sys);
    let app = roots.cgroup.join(MANAGER).join("app.slice");

    // The dwarf: its main process in the unit, a cargo child one cgroup down.
    let unit = app.join(DWARF_UNIT);
    write(
        &unit.join("cpu.stat"),
        "usage_usec 12500000\nuser_usec 10000000\nsystem_usec 2500000\nnr_periods 0\n",
    );
    write(&unit.join("io.stat"), "8:32 rbytes=4096 wbytes=3000000000 rios=1 wios=9 dbytes=0 dios=0\n8:16 rbytes=8192 wbytes=1000 rios=2 wios=1 dbytes=0 dios=0\n7:0 rbytes=512 wbytes=0 rios=1 wios=0 dbytes=0 dios=0\n");
    write(&unit.join("memory.current"), "314572800\n");
    write(&unit.join("memory.peak"), "943718400\n");
    write(&unit.join("cgroup.procs"), "101\n");
    write(&unit.join("leaf/cgroup.procs"), "102\n");

    // A unit that is not a dwarf, and spira-runtime's own.
    write(&app.join("lc-serve.service/cgroup.procs"), "50\n");
    write(&app.join("spira-runtime-prod.service/cgroup.procs"), "60\n");

    // The Concierge's session scope, where a hand build's cargo runs.
    let scope = app.join(SCOPE);
    write(&scope.join("cpu.stat"), "usage_usec 7000000\n");
    write(
        &scope.join("io.stat"),
        "8:16 rbytes=0 wbytes=6700000000 rios=0 wios=99 dbytes=0 dios=0\n",
    );
    write(&scope.join("memory.current"), "1000\n");
    write(&scope.join("memory.peak"), "2000\n");
    write(&scope.join("cgroup.procs"), "201\n202\n");

    let worktree = roots.run_dir.join("worktree/sp-abc");
    let hand = roots.run_dir.join("worktree/sp-xyz-hand");
    write(&worktree.join("src/lib.rs"), &"x".repeat(10_000));
    // What the dwarf leaves on disk: its worktree's link into the checkout, and its name.
    write(
        &worktree.join(".git"),
        "gitdir: h/x/spira/.git/worktrees/sp-abc\n",
    );
    write(&roots.run_dir.join("dwarf-builder-sp-abc.name"), "fjalar");
    write(&roots.run_dir.join("dwarf-builder-sp-abd.name"), "other");
    write(&hand.join("Cargo.toml"), &"z".repeat(3_000));

    let p = &roots.proc_dir;
    write(
        &p.join("self/cgroup"),
        &format!("0::/{MANAGER}/app.slice/spira-runtime-prod.service\n"),
    );
    write(&p.join("self/mountinfo"), MOUNTINFO);

    let mut f = Fixture {
        _dir: dir,
        roots,
        worktree: worktree.clone(),
        build: PathBuf::new(),
        hand: hand.clone(),
        hand_build: PathBuf::new(),
        leases: vec![],
    };
    f.build = f.hold(
        HolderKind::Dwarf,
        "sp-abc",
        &format!("{MANAGER}/app.slice/{DWARF_UNIT}/leaf"),
        &worktree,
    );
    f.hand_build = f.hold(
        HolderKind::Hand,
        "sp-xyz",
        &format!("{MANAGER}/app.slice/{SCOPE}"),
        &hand,
    );
    write(&f.build.join("debug/libfoo.rlib"), &"y".repeat(20_000));
    write(&f.hand_build.join("debug/bar"), &"w".repeat(40_000));
    f
}

fn allocated(paths: &[&Path]) -> u64 {
    fn walk(p: &Path) -> u64 {
        let m = std::fs::symlink_metadata(p).unwrap();
        let own = m.blocks() * 512;
        if m.is_dir() {
            own + std::fs::read_dir(p)
                .unwrap()
                .map(|e| walk(&e.unwrap().path()))
                .sum::<u64>()
        } else {
            own
        }
    }
    paths.iter().map(|p| walk(p)).sum()
}

#[test_id(tf96wfb)]
#[test]
fn cgroup_files_parse_to_their_counters() {
    assert_eq!(
        cpu_usage_usec("usage_usec 609769044\nuser_usec 414257398\nsystem_usec 195511646\n"),
        Some(609_769_044)
    );
    assert_eq!(
        cpu_usage_usec("user_usec 1\n"),
        None,
        "no usage_usec is no reading, not zero"
    );
    assert_eq!(
        io_stat("8:48 rbytes=202644996096 wbytes=1562428784640 rios=6920043 wios=8189743 dbytes=0 dios=0\n252:0 rbytes=7 wbytes=9 rios=1 wios=1 dbytes=0 dios=0\n\n"),
        vec![("8:48".to_string(), 202_644_996_096, 1_562_428_784_640), ("252:0".to_string(), 7, 9)]
    );
    assert_eq!(
        io_stat(""),
        vec![],
        "a cgroup that has done no IO has an empty io.stat"
    );
    assert_eq!(scalar("2189565952\n"), Some(2_189_565_952));
    assert_eq!(scalar("max\n"), None);
}

#[test_id(tkzmoz6)]
#[test]
fn a_disk_is_named_by_the_mount_of_its_filesystem_root() {
    let f = fixture();
    assert_eq!(
        whole_disk(&f.roots.sys, "8:33"),
        Some(("8:32".into(), "sdc".into())),
        "a partition walks up to its disk"
    );
    assert_eq!(
        whole_disk(&f.roots.sys, "8:32"),
        Some(("8:32".into(), "sdc".into()))
    );
    assert_eq!(
        whole_disk(&f.roots.sys, "252:0"),
        Some(("252:0".into(), "dm-0".into()))
    );
    assert_eq!(whole_disk(&f.roots.sys, "9:9"), None);
    let d = disks(MOUNTINFO, |mm| whole_disk(&f.roots.sys, mm));
    let got: Vec<(&str, &str, &str, &str)> = d
        .iter()
        .map(|(k, d)| {
            (
                k.as_str(),
                d.device.as_str(),
                d.mount.as_str(),
                d.role.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("252:0", "dm-0", std::path::MAIN_SEPARATOR_STR, "root"),
            ("8:16", "sdb", "srv/ssd-a", "ssd-a"),
            ("8:32", "sdc", "srv/ssd-b", "ssd-b")
        ],
        "bind mounts of a subtree do not name the disk"
    );
}

fn read_disks(mountinfo: &str, plant: impl Fn(&Path)) -> Result<Vec<String>, String> {
    let dir = testkit::TempDir::new("runtime-mounted-disks");
    let sys = dir.path().join("sys");
    plant(&sys);
    let table = dir.path().join("mountinfo");
    write(&table, mountinfo);
    mounted_disks(&table, &sys)
}

const ONE_DISK: &str = "\
25 1 8:17 / / rw - ext4 /dev/root rw
26 25 8:17 / /boot/efi rw - vfat /dev/sdb15 rw
27 25 0:27 / /proc rw - proc proc rw
";

#[test_id(tenh1dp)]
#[test]
fn two_filesystems_of_one_disk_are_one_disk() {
    assert_eq!(read_disks(ONE_DISK, plant_sys), Ok(vec!["sdb".to_string()]));
}

#[test_id(tutv1wv)]
#[test]
fn a_mapper_root_and_a_partition_elsewhere_are_two_disks() {
    let mounts = "25 1 252:0 / / rw - ext4 /dev/mapper/vg-lv rw\n30 25 8:17 / /srv/ssd-a rw - ext4 /dev/sdb1 rw\n";
    assert_eq!(
        read_disks(mounts, plant_sys),
        Ok(vec!["dm-0".to_string(), "sdb".to_string()])
    );
}

/// [`plant_sys`] plus sdb2 (8:18), and for each `(dm, MAJ:MIN, slaves)` the mapper device with
/// the `slaves/` links sysfs gives it; a slave is a partition or an earlier mapper device.
fn plant_mapped(sys: &Path, mapped: &[(&str, &str, &[&str])]) {
    plant_sys(sys);
    let sdb2 = sys.join("devices/pci0/block/sdb/sdb2");
    write(&sdb2.join("dev"), "8:18\n");
    write(&sdb2.join("partition"), "2\n");
    symlink(
        "../../devices/pci0/block/sdb/sdb2",
        sys.join("dev/block/8:18"),
    )
    .unwrap();
    for (name, majmin, slaves) in mapped {
        let dm = sys.join("devices/virtual/block").join(name);
        write(&dm.join("dev"), &format!("{majmin}\n"));
        let link = sys.join("dev/block").join(majmin);
        if !link.is_symlink() {
            symlink(format!("../../devices/virtual/block/{name}"), link).unwrap();
        }
        std::fs::create_dir_all(dm.join("slaves")).unwrap();
        for slave in *slaves {
            let target = match slave.strip_prefix("dm-") {
                Some(_) => format!("../../{slave}"),
                None => format!(
                    "../../../../pci0/block/{}/{slave}",
                    slave.trim_end_matches(char::is_numeric)
                ),
            };
            symlink(target, dm.join("slaves").join(slave)).unwrap();
        }
    }
}

const MAPPER_ROOT: &str = "25 1 252:0 / / rw - ext4 /dev/mapper/vg-lv rw\n";

#[test_id(tm3kvcq)]
#[test]
fn a_mapper_root_and_boot_on_the_disk_under_it_are_one_disk() {
    let mounts = format!("{MAPPER_ROOT}26 25 8:18 / /boot rw - ext4 /dev/sdb2 rw\n");
    assert_eq!(
        read_disks(&mounts, |sys| plant_mapped(
            sys,
            &[("dm-0", "252:0", &["sdb1"])]
        )),
        Ok(vec!["sdb".to_string()])
    );
}

#[test_id(tb5q9vd)]
#[test]
fn stacked_mapper_devices_resolve_to_the_disk_at_the_bottom() {
    let mounts =
        "25 1 252:1 / / rw - ext4 /dev/mapper/root rw\n26 25 8:18 / /boot rw - ext4 /dev/sdb2 rw\n";
    let luks_on_lvm = |sys: &Path| {
        plant_mapped(
            sys,
            &[("dm-0", "252:0", &["sdb1"]), ("dm-1", "252:1", &["dm-0"])],
        )
    };
    assert_eq!(read_disks(mounts, luks_on_lvm), Ok(vec!["sdb".to_string()]));
}

#[test_id(t09z144)]
#[test]
fn a_mapper_device_across_two_disks_counts_both() {
    assert_eq!(
        read_disks(MAPPER_ROOT, |sys| plant_mapped(
            sys,
            &[("dm-0", "252:0", &["sdb1", "sdc1"])]
        )),
        Ok(vec!["sdb".to_string(), "sdc".to_string()])
    );
}

#[test_id(twxe2o1)]
#[test]
fn a_mapper_root_and_a_partition_of_another_disk_are_two_physical_disks() {
    let mounts = format!("{MAPPER_ROOT}30 25 8:33 / /srv/ssd-a rw - ext4 /dev/sdc1 rw\n");
    assert_eq!(
        read_disks(&mounts, |sys| plant_mapped(
            sys,
            &[("dm-0", "252:0", &["sdb1"])]
        )),
        Ok(vec!["sdb".to_string(), "sdc".to_string()])
    );
}

#[test_id(t65k375)]
#[test]
fn a_slaves_directory_that_cannot_be_read_cannot_be_counted() {
    // A file where the directory should be fails the read for every user, root included.
    let plant = |sys: &Path| {
        plant_sys(sys);
        write(&sys.join("devices/virtual/block/dm-0/slaves"), "");
    };
    let why = read_disks(MAPPER_ROOT, plant).unwrap_err();
    assert!(why.contains("block/dm-0/slaves"), "{why}");
}

#[test_id(tgpnjjt)]
#[test]
fn a_slave_whose_device_cannot_be_read_cannot_be_counted() {
    let plant = |sys: &Path| {
        plant_mapped(sys, &[("dm-0", "252:0", &["sdb1"])]);
        std::fs::remove_file(sys.join("devices/pci0/block/sdb/sdb1/dev")).unwrap();
    };
    let why = read_disks(MAPPER_ROOT, plant).unwrap_err();
    assert!(why.contains("slaves/sdb1/dev"), "{why}");
}

#[test_id(tt79sop)]
#[test]
fn a_loop_mounted_image_is_not_a_disk() {
    let with_snap = format!("{ONE_DISK}40 25 7:0 / /snap/core/1 ro - squashfs /dev/loop0 ro\n");
    let plant = |sys: &Path| {
        plant_sys(sys);
        write(&sys.join("devices/virtual/block/loop0/dev"), "7:0\n");
        symlink(
            "../../devices/virtual/block/loop0",
            sys.join("dev/block/7:0"),
        )
        .unwrap();
    };
    assert_eq!(read_disks(&with_snap, plant), Ok(vec!["sdb".to_string()]));
    let loop_root =
        "25 1 7:0 / / rw - ext4 /dev/loop0 rw\n30 25 8:17 / /srv/ssd-a rw - ext4 /dev/sdb1 rw\n";
    assert_eq!(
        read_disks(loop_root, plant),
        Ok(vec!["loop0".to_string(), "sdb".to_string()]),
        "the disk under / is always counted"
    );
}

#[test_id(tyuwz8b)]
#[test]
fn the_disk_under_a_root_mounted_from_a_subtree_is_counted() {
    let mounts = "25 1 252:0 /rootfs / rw - ext4 /dev/mapper/vg-lv rw\n30 25 8:17 / /srv/ssd-a rw - ext4 /dev/sdb1 rw\n";
    assert_eq!(
        read_disks(mounts, plant_sys),
        Ok(vec!["dm-0".to_string(), "sdb".to_string()])
    );
}

#[test_id(ttwn3y4)]
#[test]
fn an_unreadable_device_tree_cannot_be_counted() {
    let why = read_disks(ONE_DISK, |_| {}).unwrap_err();
    assert!(why.contains("dev/block/8:17"), "{why}");
}

#[test_id(tua6r7p)]
#[test]
fn an_unreadable_mount_table_cannot_be_counted() {
    let dir = testkit::TempDir::new("runtime-mounted-disks");
    let why = mounted_disks(&dir.path().join("mountinfo"), dir.path()).unwrap_err();
    assert!(why.contains("mountinfo"), "{why}");
}

#[test_id(thkht6y)]
#[test]
fn a_filesystem_whose_disk_the_mount_table_hides_cannot_be_counted() {
    for mounts in [
        "25 1 0:30 /@ / rw - btrfs /dev/sdb1 rw\n".to_string(),
        format!("{ONE_DISK}41 25 0:31 / /data rw - zfs tank rw\n"),
        "27 25 0:27 / /proc rw - proc proc rw\n".to_string(),
    ] {
        assert!(read_disks(&mounts, plant_sys).is_err(), "{mounts}");
    }
}

#[test_id(t89wz8y)]
#[test]
fn a_directory_is_the_bytes_allocated_under_it() {
    let f = fixture();
    assert_eq!(dir_bytes(&f.worktree), allocated(&[&f.worktree]));
    assert!(
        dir_bytes(&f.worktree) >= 10_000,
        "{}",
        dir_bytes(&f.worktree)
    );
    assert_eq!(dir_bytes(&f.roots.run_dir.join("no-such")), 0);
}

#[test_id(t20ycgc)]
#[test]
fn each_live_dwarf_and_each_hand_scope_is_one_sample() {
    let f = fixture();
    let got = sample(&f.roots);
    assert_eq!(
        got.iter()
            .map(|s| (s.kind, s.unit.as_str()))
            .collect::<Vec<_>>(),
        [(Kind::Dwarf, DWARF_UNIT), (Kind::Hand, SCOPE)],
        "{got:#?}"
    );

    let d = &got[0];
    assert_eq!(
        (
            d.rune.as_str(),
            d.name.as_str(),
            d.bead.as_str(),
            d.repo.as_str()
        ),
        ("builder", "fjalar", "sp-abc", "spira")
    );
    assert_eq!(d.cgroup, format!("{MANAGER}/app.slice/{DWARF_UNIT}"));
    assert_eq!(d.started_ms, Some(1_762_500_000_000));
    assert_eq!(d.cpu_usec, 12_500_000);
    assert_eq!(d.cpu_seconds(), 12.5);
    assert_eq!(
        (d.memory_current, d.memory_peak),
        (314_572_800, 943_718_400)
    );
    assert_eq!(
        d.io,
        [
            DeviceIo {
                device: "7:0".into(),
                mount: String::new(),
                role: "7:0".into(),
                read_bytes: 512,
                write_bytes: 0
            },
            DeviceIo {
                device: "sdb".into(),
                mount: "srv/ssd-a".into(),
                role: "ssd-a".into(),
                read_bytes: 8192,
                write_bytes: 1000
            },
            DeviceIo {
                device: "sdc".into(),
                mount: "srv/ssd-b".into(),
                role: "ssd-b".into(),
                read_bytes: 4096,
                write_bytes: 3_000_000_000
            },
        ],
        "each disk by its kernel name and its mount; one sysfs cannot name keeps its MAJ:MIN"
    );
    assert_eq!(
        (d.worktree.as_str(), d.worktree_bytes),
        (
            f.worktree.to_str().unwrap(),
            Some(allocated(&[&f.worktree]))
        )
    );
    assert_eq!(
        (d.build_dir.as_str(), d.build_dir_bytes),
        (f.build.to_str().unwrap(), Some(allocated(&[&f.build]))),
        "the build directory is the one the dwarf's children were given"
    );

    let h = &got[1];
    assert_eq!(
        (h.rune.as_str(), h.name.as_str(), h.bead.as_str()),
        ("hand", "hand", "sp-xyz")
    );
    assert_eq!(
        (h.cpu_usec, h.memory_current, h.memory_peak),
        (7_000_000, 1000, 2000)
    );
    assert_eq!(
        h.io,
        vec![DeviceIo {
            device: "sdb".into(),
            mount: "srv/ssd-a".into(),
            role: "ssd-a".into(),
            read_bytes: 0,
            write_bytes: 6_700_000_000
        }]
    );
    assert_eq!(
        (h.worktree.as_str(), h.worktree_bytes),
        (f.hand.to_str().unwrap(), Some(allocated(&[&f.hand])))
    );
    assert_eq!(
        (h.build_dir.as_str(), h.build_dir_bytes),
        (
            f.hand_build.to_str().unwrap(),
            Some(allocated(&[&f.hand_build]))
        )
    );
    assert_eq!(h.started_ms, None);
}

#[test_id(tzrxr4x)]
#[test]
fn no_dwarf_and_no_hand_build_is_no_sample() {
    let mut f = fixture();
    std::fs::remove_dir_all(
        f.roots
            .cgroup
            .join(MANAGER)
            .join("app.slice")
            .join(DWARF_UNIT),
    )
    .unwrap();
    f.leases.clear();
    assert_eq!(
        sample(&f.roots),
        vec![],
        "a released lease is no hand build"
    );
}

#[test_id(tzuvl30)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "counts read calls, which only Linux reports for a thread"
)]
#[test]
fn an_idle_sample_makes_no_read_call() {
    let mut f = fixture();
    std::fs::remove_dir_all(
        f.roots
            .cgroup
            .join(MANAGER)
            .join("app.slice")
            .join(DWARF_UNIT),
    )
    .unwrap();
    std::fs::remove_dir_all(f.roots.cgroup.join(MANAGER).join("app.slice").join(SCOPE)).unwrap();
    f.leases.clear();
    write(&f.roots.proc_dir.join("50/stat"), "50 (lc-serve) S 1\n");
    write(
        &f.roots.proc_dir.join("60/stat"),
        "60 (spira-runtime) S 1\n",
    );
    assert_eq!(sample(&f.roots), vec![]);
    let before = crate::ports::thread_read_calls().expect("syscr is readable");
    assert_eq!(sample(&f.roots), vec![]);
    let reads = crate::ports::read_calls_since(before).unwrap();
    assert_eq!(reads, 0, "an idle sample reads nothing");
}

#[test_id(tqk3pwr)]
#[test]
fn a_hand_lease_inside_a_dwarfs_unit_is_not_a_second_row() {
    let mut f = fixture();
    let tree = f.hand.clone();
    f.hold(
        HolderKind::Hand,
        "sp-nested",
        &format!("{MANAGER}/app.slice/{DWARF_UNIT}/leaf"),
        &tree,
    );
    let got = sample(&f.roots);
    assert_eq!(
        got.iter().filter(|s| s.kind == Kind::Hand).count(),
        1,
        "{got:#?}"
    );
}

#[test_id(t273sfw)]
#[test]
fn two_hand_leases_in_one_scope_are_one_row_naming_both() {
    let mut f = fixture();
    let tree = f.hand.clone();
    f.hold(
        HolderKind::Hand,
        "sp-two",
        &format!("{MANAGER}/app.slice/{SCOPE}"),
        &tree,
    );
    let got = sample(&f.roots);
    let hands: Vec<&Sample> = got.iter().filter(|s| s.kind == Kind::Hand).collect();
    assert_eq!(
        hands.iter().map(|h| h.bead.as_str()).collect::<Vec<_>>(),
        ["sp-two,sp-xyz"],
        "{got:#?}"
    );
}

const CONTAINER_ID: &str = "fa3f63aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn plant_container(f: &Fixture, parent: &str, cid_name: Option<&str>) -> String {
    let scope = format!("libpod-{CONTAINER_ID}.scope");
    let dir = f.roots.cgroup.join(MANAGER).join(parent).join(&scope);
    write(
        &dir.join("io.stat"),
        "8:32 rbytes=11 wbytes=339600000 rios=1 wios=9 dbytes=0 dios=0\n",
    );
    write(&dir.join("container/cgroup.procs"), "301\n");
    if let Some(name) = cid_name {
        write(&f.roots.tmp.join(format!("{name}.cid")), CONTAINER_ID);
    }
    format!("{MANAGER}/{parent}/{scope}")
}

#[test_id(ty9f5lw)]
#[test]
fn a_libpod_scope_is_one_container_sample_named_by_its_cid_file() {
    let f = fixture();
    let cg = plant_container(&f, "user.slice", Some("testenv-x-unit"));
    let got = sample(&f.roots);
    let c: Vec<&Sample> = got.iter().filter(|s| s.kind == Kind::Container).collect();
    assert_eq!(c.len(), 1, "{got:#?}");
    assert_eq!(
        (c[0].name.as_str(), c[0].rune.as_str(), c[0].cgroup.as_str()),
        ("testenv-x-unit", "container", cg.as_str())
    );
    assert_eq!(
        c[0].io,
        vec![DeviceIo {
            device: "sdc".into(),
            mount: "srv/ssd-b".into(),
            role: "ssd-b".into(),
            read_bytes: 11,
            write_bytes: 339_600_000
        }]
    );
    assert_eq!((c[0].worktree_bytes, c[0].build_dir_bytes), (None, None));
}

#[test_id(tx5iryz)]
#[test]
fn a_libpod_scope_with_no_cid_file_is_named_by_its_id_prefix() {
    let f = fixture();
    plant_container(&f, "user.slice", None);
    let got = sample(&f.roots);
    let c: Vec<&Sample> = got.iter().filter(|s| s.kind == Kind::Container).collect();
    assert_eq!(
        c.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["fa3f63aaaaaa"]
    );
}

#[test_id(tdd4me7)]
#[test]
fn a_libpod_scope_under_a_dwarf_is_not_sampled_twice() {
    let f = fixture();
    plant_container(
        &f,
        &format!("app.slice/{DWARF_UNIT}"),
        Some("testenv-x-unit"),
    );
    assert!(sample(&f.roots).iter().all(|s| s.kind != Kind::Container));
}

#[test_id(twe7zdu)]
#[test]
fn nested_scopes_each_take_their_own_cid_files_name() {
    let f = fixture();
    plant_container(&f, "user.slice/nested.slice", Some("testenv-x-unit"));
    let other = "bb".repeat(32);
    let dir = f
        .roots
        .cgroup
        .join(MANAGER)
        .join("user.slice")
        .join(format!("libpod-{other}.scope"));
    write(
        &dir.join("io.stat"),
        "8:16 rbytes=1 wbytes=2 rios=0 wios=0 dbytes=0 dios=0\n",
    );
    write(
        &f.roots.tmp.join("testenv-y-unit.cid"),
        &format!("{other}\n"),
    );
    write(&f.roots.tmp.join("short.cid"), "cc");
    write(&f.roots.tmp.join("unrelated.txt"), &other);
    plant_container(&f, &format!("app.slice/{SCOPE}"), None);
    let mut names: Vec<String> = sample(&f.roots)
        .into_iter()
        .filter(|s| s.kind == Kind::Container)
        .map(|s| s.name)
        .collect();
    names.sort();
    assert_eq!(names, ["testenv-x-unit", "testenv-y-unit"]);
}

#[test_id(to53krx)]
#[test]
fn a_nested_scope_below_a_plain_unit_is_not_looked_for_at_idle() {
    let mut f = fixture();
    let app = f.roots.cgroup.join(MANAGER).join("app.slice");
    std::fs::remove_dir_all(app.join(DWARF_UNIT)).unwrap();
    std::fs::remove_dir_all(app.join(SCOPE)).unwrap();
    f.leases.clear();
    plant_container(&f, "app.slice/lc-serve.service", None);
    assert_eq!(
        sample(&f.roots),
        vec![],
        "no dwarf, lease or cid file: no walk below the units"
    );
}

#[test_id(t2n7q6k)]
#[test]
fn a_dwarf_a_hand_lease_and_a_nested_scope_are_each_sampled() {
    let f = fixture();
    plant_container(&f, "app.slice/lc-serve.service", None);
    let got = sample(&f.roots);
    let kinds: Vec<Kind> = got.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [Kind::Dwarf, Kind::Hand, Kind::Container],
        "{got:#?}"
    );
}

#[test_id(td4n1yg)]
#[test]
fn a_cid_file_alone_makes_the_nested_scope_found() {
    let mut f = fixture();
    let app = f.roots.cgroup.join(MANAGER).join("app.slice");
    std::fs::remove_dir_all(app.join(DWARF_UNIT)).unwrap();
    std::fs::remove_dir_all(app.join(SCOPE)).unwrap();
    f.leases.clear();
    plant_container(&f, "app.slice/lc-serve.service", Some("testenv-x-unit"));
    let got = sample(&f.roots);
    assert_eq!(
        got.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["testenv-x-unit"]
    );
}

const GATE_UNIT: &str = "spira-run-gate.worker-0_2fgate_2f1.service";
const BATCHER_UNIT: &str = "spira-run-batcher.local-spira.49b8ff96a071.certify1.service";

#[test_id(tuoiw28)]
#[test]
fn unit_names_fold_to_a_bounded_class() {
    let class = |n: &str| unit_class(n);
    let same = |c: &str| (c.to_string(), c.to_string());
    assert_eq!(
        class("spira-run-gate.worker-0_2fgate_2f9c1e.service"),
        same("gate-worker")
    );
    assert_eq!(
        class("spira-run-sentinel_2dcall-builder_2d1795634659026_2d0.service"),
        same("builder")
    );
    assert_eq!(class(BATCHER_UNIT), same("round"));
    assert_eq!(
        class(&crate::units::unit_name("batcher.local", "spira.image-abc").unwrap()),
        same("image-build")
    );
    assert_eq!(
        class("spira-run-landing_2dstart-landing.service"),
        same("pass-landing")
    );
    assert_eq!(
        class("spira-run-sentinel_2dtick-x.service"),
        same("sentinel-tick")
    );
    assert_eq!(
        class("spira-dwarf-skuld-directed-1762500000.service"),
        same("skuld")
    );
    assert_eq!(class("run-p13533-i29036.service"), same("run"));
    assert_eq!(class("run-p13533-i29036.scope"), same("run"));
    assert_eq!(class("tmux-spawn-6f1c2.scope"), same("tmux-spawn.scope"));
    assert_eq!(
        class("spira-runtime-prod.service"),
        (
            "spira-runtime".to_string(),
            "spira-runtime-prod.service".to_string()
        )
    );
    assert_eq!(
        class("lc-serve.service"),
        ("lc-serve".to_string(), "lc-serve.service".to_string())
    );
}

#[test_id(tx91pnu)]
#[test]
fn every_unit_is_one_row_and_the_manager_is_the_total() {
    let f = fixture();
    let manager = f.roots.cgroup.join(MANAGER);
    let app = manager.join("app.slice");
    write(&manager.join("cpu.stat"), "usage_usec 99000000\n");
    write(
        &manager.join("io.stat"),
        "8:32 rbytes=1 wbytes=500 rios=1 wios=7\n",
    );
    write(&manager.join("pids.current"), "40\n");
    write(&manager.join("pids.peak"), "90\n");
    write(
        &app.join(GATE_UNIT).join("cpu.stat"),
        "usage_usec 3000000\n",
    );
    write(
        &app.join(GATE_UNIT).join("io.stat"),
        "8:33 rbytes=0 wbytes=100 rios=0 wios=2\n8:32 rbytes=0 wbytes=50 rios=0 wios=3\n",
    );
    write(&app.join(GATE_UNIT).join("pids.current"), "3\n");
    write(&app.join(GATE_UNIT).join("pids.peak"), "8\n");
    write(
        &app.join(GATE_UNIT).join("memory.stat"),
        "anon 700\nfile 500\nfile_mapped 3\nshmem 200\nshmem_thp 9\n",
    );
    write(&app.join(GATE_UNIT).join("memory.max"), "9000\n");
    write(&app.join(BATCHER_UNIT).join("memory.max"), "max\n");
    write(
        &app.join(BATCHER_UNIT).join("cpu.stat"),
        "usage_usec 1000000\n",
    );
    write(
        &app.join("run-p13533-i29036.service/cpu.stat"),
        "usage_usec 5\n",
    );
    let got = units(&f.roots);
    let by = |unit: &str| {
        got.iter()
            .find(|u| u.unit == unit)
            .unwrap_or_else(|| panic!("{unit} in {got:?}"))
    };

    let total = &got[0];
    assert_eq!(
        (
            total.class.as_str(),
            total.cpu_usec,
            total.pids_current,
            total.pids_peak
        ),
        ("_total", 99_000_000, 40, 90)
    );
    assert_eq!(
        total.io,
        [UnitDisk {
            device: "sdc".into(),
            role: "ssd-b".into(),
            on: vec![],
            read_bytes: 1,
            write_bytes: 500,
            write_ios: 7
        }]
    );

    let gate = by("gate-worker");
    assert_eq!(
        gate.memory,
        UnitMemory {
            anon: 700,
            file: 500,
            shmem: 200,
            max: Some(9000)
        }
    );
    assert!(got
        .iter()
        .any(|u| u.cgroup.ends_with(BATCHER_UNIT) && u.memory.max.is_none()));
    assert_eq!(
        (
            gate.class.as_str(),
            gate.cpu_usec,
            gate.pids_current,
            gate.pids_peak
        ),
        ("gate-worker", 3_000_000, 3, 8)
    );
    assert_eq!(
        gate.io,
        [UnitDisk {
            device: "sdc".into(),
            role: "ssd-b".into(),
            on: vec![],
            read_bytes: 0,
            write_bytes: 150,
            write_ios: 5
        }],
        "a partition and its disk are one disk"
    );
    assert_eq!(by("round").cpu_usec, 1_000_000);
    assert_eq!(by("run").class, "run");
    assert_eq!(by("spira-runtime-prod.service").class, "spira-runtime");
    let disk = |device: &str, role: &str, read_bytes, write_bytes, write_ios| UnitDisk {
        device: device.into(),
        role: role.into(),
        on: vec![],
        read_bytes,
        write_bytes,
        write_ios,
    };
    assert_eq!(
        by("builder").io,
        [
            disk("7:0", "7:0", 512, 0, 0),
            disk("sdb", "ssd-a", 8192, 1000, 1),
            disk("sdc", "ssd-b", 4096, 3_000_000_000, 9)
        ]
    );
    assert_eq!(got.iter().filter(|u| u.class == "_total").count(), 1);
}

#[test_id(tw4c8ne)]
#[test]
fn system_units_are_rows_and_a_stacked_disk_names_the_disks_under_it() {
    let f = fixture();
    write(
        &f.roots
            .sys
            .join("devices/virtual/block/dm-0/slaves/sdb1/dev"),
        "8:17\n",
    );
    let system = f.roots.cgroup.join("system.slice");
    write(
        &system.join("cron.service/io.stat"),
        "252:0 rbytes=5 wbytes=6 rios=1 wios=2\n8:16 rbytes=5 wbytes=6 rios=1 wios=2\n",
    );
    for unit in [
        "system-getty.slice/getty@tty1.service",
        "run-u12.service",
        "tmp.mount",
    ] {
        write(&system.join(unit).join("cpu.stat"), "usage_usec 1\n");
    }
    assert_eq!(system_io_accounted(&f.roots), None);
    write(&system.join("cgroup.subtree_control"), "cpu memory pids\n");
    assert_eq!(system_io_accounted(&f.roots), Some(false));
    write(
        &system.join("cgroup.subtree_control"),
        "cpu io memory pids\n",
    );
    assert_eq!(system_io_accounted(&f.roots), Some(true));

    let got: Vec<UnitCounters> = units(&f.roots).into_iter().filter(|u| u.system).collect();
    assert_eq!(
        got.iter()
            .map(|u| (u.class.as_str(), u.unit.as_str()))
            .collect::<Vec<_>>(),
        [
            ("system", "cron.service"),
            ("system", "run"),
            ("system", "getty@.service")
        ]
    );
    let on: Vec<(&str, &[String])> = got[0]
        .io
        .iter()
        .map(|d| (d.device.as_str(), d.on.as_slice()))
        .collect();
    assert_eq!(on, [("dm-0", &["sdb".to_string()][..]), ("sdb", &[][..])]);
}
