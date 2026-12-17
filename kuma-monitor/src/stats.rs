//! The machine's vitals: the reads that are not about processes.
//! Load, uptime, pressure (PSI), network and disk throughput, and
//! per-core cpu. Every source is one small file read per beat, and
//! the parsers are pure so the tests can pin them.

use std::path::PathBuf;
use std::time::Instant;

/// One beat of the machine's state, at the same 1s tick as the table.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Vitals {
    /// 1, 5 and 15 minute load averages.
    pub load: [f32; 3],
    /// Seconds since boot.
    pub uptime_secs: f64,
    /// Pressure: "some" tasks stalled, avg10, for cpu, memory and io.
    /// None where the kernel predates PSI or the file is unreadable.
    pub psi: [Option<f32>; 3],
    /// Throughput in bytes per second since the previous beat.
    pub net_rx: f64,
    pub net_tx: f64,
    pub io_read: f64,
    pub io_write: f64,
    /// The same throughput per interface (lo excluded) and per
    /// whole disk, name-sorted: the drop-downs' raw material. The
    /// first beat reads zeros like the sums.
    pub nets: Vec<(String, f64, f64)>,
    pub disks: Vec<(String, f64, f64)>,
    /// The cpu's temperature in degrees celsius. None where no
    /// known sensor chip exists (containers, some VMs).
    pub cpu_temp: Option<f32>,
    /// Instantaneous scheduler counts: the numbers the load average
    /// is a decayed memory of.
    pub procs_running: u32,
    pub procs_blocked: u32,
    /// How many cpuN lines the kernel reports.
    pub core_count: usize,
    /// The anatomy of RAM at this beat: disjoint buckets that close
    /// to the total.
    pub mem: MemInfo,
    /// The laptop's batteries, by name. Empty on a computer without
    /// one, which hides the battery card.
    pub batteries: Vec<kuma_platform::battery::Battery>,
    /// The graphics cards. Empty hides their card.
    pub gpus: Vec<crate::gpu::Gpu>,
}

/// The anatomy of RAM, in bytes: where the memory went, with the
/// overlaps removed (Cached carries Shmem and SReclaimable in
/// /proc/meminfo, so the parser subtracts to keep the buckets
/// disjoint). Other is what the counters do not account, so the
/// column closes to one hundred instead of lying by omission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MemInfo {
    pub total: u64,
    /// Programs' anonymous pages: what apps actually hold.
    pub apps: u64,
    /// tmpfs and other shared memory.
    pub shared: u64,
    /// Page cache and buffers, reclaimable on demand.
    pub cache: u64,
    /// Slab minus its reclaimable part, page tables, kernel stacks.
    pub kernel: u64,
    /// Unallocated.
    pub free: u64,
    /// Boot reservations, gpu dma buffers, zram pools: counted
    /// against the total by no counter above.
    pub other: u64,
    /// The honest headroom: MemAvailable, never above total.
    pub available: u64,
}

pub(crate) struct Stats {
    /// The previous beat's per-device counters, so the drop-downs'
    /// deltas match by name.
    net_devs: Vec<(String, u64, u64)>,
    io_devs: Vec<(String, u64, u64)>,
    cores: Vec<(u64, u64)>,
    /// The hwmon chip to read the temperature from, discovered once:
    /// the sensor does not move between beats.
    temp_chip: Option<PathBuf>,
    gpus: crate::gpu::Gpus,
    last: Instant,
}

impl Stats {
    pub(crate) fn new() -> Self {
        Self {
            net_devs: Vec::new(),
            io_devs: Vec::new(),
            cores: Vec::new(),
            temp_chip: kuma_platform::sysfs::cpu_sensor_chip(),
            gpus: crate::gpu::Gpus::find(),
            last: Instant::now(),
        }
    }

    pub(crate) fn beat(&mut self) -> (Vitals, Vec<f32>) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;

        let load = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|text| kuma_platform::sysfs::loadavg(&text))
            .map(|(loads, _)| loads)
            .unwrap_or([0.; 3]);
        let uptime_secs = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|text| kuma_platform::sysfs::uptime_secs(&text))
            .unwrap_or(0.);
        let psi = [
            read_pressure("/proc/pressure/cpu"),
            read_pressure("/proc/pressure/memory"),
            read_pressure("/proc/pressure/io"),
        ];
        let cpu_temp = self.temp_chip.as_ref().and_then(|chip| read_temp(chip));
        let stat_text = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let (procs_running, procs_blocked) = parse_procs(&stat_text);
        let mem = std::fs::read_to_string("/proc/meminfo")
            .as_deref()
            .map(parse_meminfo)
            .unwrap_or_default();

        let net_devs = std::fs::read_to_string("/proc/net/dev")
            .as_deref()
            .map(parse_net_devs)
            .unwrap_or_default();
        // the totals are sums of each device's own delta: a delta of
        // sums falls to zero when a device leaves, and after a failed
        // read it would count all traffic since boot as one second's
        let nets = dev_rates(&net_devs, &self.net_devs, dt);
        let (net_rx, net_tx) = sum_rates(&nets);
        self.net_devs = net_devs;

        let io_devs = std::fs::read_to_string("/proc/diskstats")
            .as_deref()
            .map(parse_disk_devs)
            .unwrap_or_default();
        let disks = dev_rates(&io_devs, &self.io_devs, dt);
        let (io_read, io_write) = sum_rates(&disks);
        self.io_devs = io_devs;

        let core_usage = self.core_beat(&stat_text);
        let core_count = self.cores.len();

        (
            Vitals {
                load,
                uptime_secs,
                psi,
                net_rx,
                net_tx,
                io_read,
                io_write,
                nets,
                disks,
                cpu_temp,
                procs_running,
                procs_blocked,
                core_count,
                mem,
                batteries: kuma_platform::battery::read(),
                gpus: self.gpus.read(),
            },
            core_usage,
        )
    }

    /// Per-core usage against the previous beat: (busy time, total
    /// time) deltas per core, htop's math from /proc/stat.
    fn core_beat(&mut self, text: &str) -> Vec<f32> {
        // the parse and the percent math are the platform's; the
        // sampler state is the previous beat's core pairs
        let cores = kuma_platform::sysfs::cpu_sample(text)
            .map(|sample| sample.cores)
            .unwrap_or_default();
        let usage = kuma_platform::sysfs::core_percents(&self.cores, &cores);
        self.cores = cores;
        usage
    }
}

/// "some avg10=0.34 avg60=1.20 avg300=2.00 total=6000": the "some"
/// avg10 line, in percent of the time any task was stalled.
fn parse_pressure(text: &str) -> Option<f32> {
    let line = text.lines().find(|line| line.starts_with("some"))?;
    let field = line.split_whitespace().find(|f| f.starts_with("avg10="))?;
    field
        .trim_start_matches("avg10=")
        .trim_end_matches('%')
        .parse()
        .ok()
}

/// The scheduler's instantaneous counts from /proc/stat: the numbers
/// the load average is a decayed memory of.
fn parse_procs(text: &str) -> (u32, u32) {
    let field = |wanted: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(wanted))
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or(0)
    };
    (field("procs_running "), field("procs_blocked "))
}

fn read_pressure(path: &str) -> Option<f32> {
    parse_pressure(&std::fs::read_to_string(path).ok()?)
}

/// The chip's hottest input, in degrees celsius: the platform's
/// read (the union of the family's walks), f32 the Vitals' shape.
fn read_temp(chip: &std::path::Path) -> Option<f32> {
    kuma_platform::sysfs::hottest_input(chip)
}

/// Per-interface rx/tx byte counters, lo excluded, name-sorted.
fn parse_net_devs(text: &str) -> Vec<(String, u64, u64)> {
    let mut devs = Vec::new();
    for line in text.lines() {
        let Some((name, fields)) = line.split_once(':') else {
            continue;
        };
        if name.trim() == "lo" {
            continue;
        }
        // every field a number, or the line is skipped whole: dropping
        // one would shift the tx bytes onto another counter
        let Some(fields) = fields
            .split_whitespace()
            .map(|f| f.parse::<u64>().ok())
            .collect::<Option<Vec<u64>>>()
            .filter(|fields| fields.len() > 8)
        else {
            continue;
        };
        // rx bytes then seven fields, then tx bytes
        devs.push((name.trim().to_string(), fields[0], fields[8]));
    }
    devs.sort_by(|a, b| a.0.cmp(&b.0));
    devs
}

/// Per-whole-disk read/write sector counters, name-sorted.
/// Partitions would double-count their parent's sectors; loops and
/// zram are not disk throughput. /proc/diskstats counts sectors, and
/// the kernel has said 512 bytes per sector for every device it has
/// ever reported here (the "in practice" of the text), so the parse
/// grows them to bytes: every consumer below (sums, rates, the view)
/// works in bytes, and the disk widgets used to under-report by
/// exactly 512x.
fn parse_disk_devs(text: &str) -> Vec<(String, u64, u64)> {
    let mut devs = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || !is_disk(fields[2]) {
            continue;
        }
        let to_bytes = |f: &str| f.parse::<u64>().ok().map(|sectors| sectors * 512);
        devs.push((
            fields[2].to_string(),
            fields.get(5).and_then(|f| to_bytes(f)).unwrap_or(0),
            fields.get(9).and_then(|f| to_bytes(f)).unwrap_or(0),
        ));
    }
    devs.sort_by(|a, b| a.0.cmp(&b.0));
    devs
}

/// Rate totals across the devices.
fn sum_rates(devs: &[(String, f64, f64)]) -> (f64, f64) {
    devs.iter()
        .fold((0., 0.), |(a, b), (_, x, y)| (a + x, b + y))
}

/// Byte totals across a device list.
#[cfg(test)]
fn sum_devs(devs: &[(String, u64, u64)]) -> (u64, u64) {
    devs.iter()
        .fold((0, 0), |(read, written), (_, a, b)| (read + a, written + b))
}

/// /proc/meminfo into the disjoint bucket set, kilobytes grown to
/// bytes. The kernel's format is fixed and the buckets subtract
/// their overlaps, so the six close to the total (other takes the
/// residue). Counters new this kernel read as zero.
fn parse_meminfo(text: &str) -> MemInfo {
    // the platform's counter lookup (None is a counter this kernel
    // does not carry); kB grown to bytes
    let kb = |wanted: &str| kuma_platform::sysfs::meminfo_kb(text, wanted).unwrap_or(0) * 1024;
    let total = kb("MemTotal");
    let free = kb("MemFree");
    let available = kb("MemAvailable");
    let buffers = kb("Buffers");
    let cached = kb("Cached");
    let sreclaimable = kb("SReclaimable");
    let shmem = kb("Shmem");
    let slab = kb("Slab");
    let apps = kb("AnonPages");
    let stacks = kb("KernelStack");
    let tables = kb("PageTables");
    let cache = (buffers + cached).saturating_sub(shmem + sreclaimable);
    let kernel = slab
        .saturating_sub(sreclaimable)
        .saturating_add(stacks)
        .saturating_add(tables);
    let accounted = apps + shmem + cache + kernel + free;
    MemInfo {
        total,
        apps,
        shared: shmem,
        cache,
        kernel,
        free,
        other: total.saturating_sub(accounted),
        available,
    }
}

/// Per-device rates against the previous beat's counters, matched by
/// name; a device new this beat reads zero, like the first beat.
fn dev_rates(
    current: &[(String, u64, u64)],
    prev: &[(String, u64, u64)],
    dt: f64,
) -> Vec<(String, f64, f64)> {
    current
        .iter()
        .map(|(name, a, b)| {
            let prev = prev.iter().find(|(n, _, _)| n == name);
            let rate = |now: u64, was: Option<u64>| match was {
                Some(was) if dt > 0. => now.saturating_sub(was) as f64 / dt,
                _ => 0.,
            };
            (
                name.clone(),
                rate(*a, prev.map(|(_, a, _)| *a)),
                rate(*b, prev.map(|(_, _, b)| *b)),
            )
        })
        .collect()
}

/// Whole disks: sdX, hdX, vdX, mmcblkN, nvmeNnM. Partitions carry a
/// trailing digit or a pN tail; loop/ram/dm/zram/sr are not disks.
fn is_disk(name: &str) -> bool {
    for prefix in ["loop", "ram", "dm-", "zram", "sr", "fd"] {
        if name.starts_with(prefix) {
            return false;
        }
    }
    for prefix in ["sd", "hd", "vd"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
        }
    }
    if let Some(rest) = name.strip_prefix("nvme") {
        let mut parts = rest.splitn(2, 'n');
        return match (parts.next(), parts.next()) {
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
                a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit())
            }
            _ => false,
        };
    }
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_digit());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pressure_and_scheduler_counts() {
        // loadavg and uptime parse in the platform now; what stays
        // local is the pressure line and /proc/stat's scheduler counts
        let psi = "some avg10=0.34 avg60=1.20 avg300=2.00 total=6000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0";
        assert_eq!(parse_pressure(psi), Some(0.34));
        assert_eq!(parse_pressure("full avg10=1.00"), None);
        let procs = "intr 123\nctxt 456\nprocs_running 3\nprocs_blocked 1";
        assert_eq!(parse_procs(procs), (3, 1));
        assert_eq!(parse_procs(""), (0, 0));
    }

    #[test]
    fn sums_interfaces_but_not_the_loopback() {
        let text = "lo: 100 1 0 0 0 0 0 0 200 1 0 0 0 0 0 0\n\
                    wlan0: 1000 2 0 0 0 0 0 0 3000 3 0 0 0 0 0 0\n\
                    eth0: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0";
        assert_eq!(sum_devs(&parse_net_devs(text)), (1010, 3020));
    }

    #[test]
    fn a_device_leaving_or_a_failed_read_makes_no_false_rate() {
        let prev = vec![
            ("eth0".to_string(), 1000, 1000),
            ("usb0".to_string(), 5000, 5000),
        ];
        // usb0 unplugged: eth0's own traffic still counts
        let now = vec![("eth0".to_string(), 1100, 1200)];
        assert_eq!(sum_rates(&dev_rates(&now, &prev, 1.)), (100., 200.));
        // a read that failed last beat: no device has a delta yet
        let after_failure = dev_rates(&now, &[], 1.);
        assert_eq!(sum_rates(&after_failure), (0., 0.));
        // a field that isn't a number skips the line, not the field
        let text =
            "eth0: 10 x 0 0 0 0 0 0 20 1 0 0 0 0 0 0\nwlan0: 1 2 0 0 0 0 0 0 3 4 0 0 0 0 0 0";
        assert_eq!(parse_net_devs(text), vec![("wlan0".to_string(), 1, 3)]);
    }

    #[test]
    fn sums_whole_disks_only() {
        let text = "   8       0 sda 100 0 2048 0 5 0 1024 0 0 0 0 0 0 0 0 0 0\n\
                    8       1 sda1 50 0 1024 0 3 0 512 0 0 0 0 0 0 0 0 0 0\n\
                    259       0 nvme0n1 200 0 4096 0 10 0 2048 0 0 0 0 0 0 0 0 0 0\n\
                    259       1 nvme0n1p1 100 0 2048 0 5 0 1024 0 0 0 0 0 0 0 0 0 0\n\
                    7       0 loop0 999 0 999 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        // the parse grows sectors to bytes (512 per sector), so the
        // sums are byte totals like the net side
        assert_eq!(
            sum_devs(&parse_disk_devs(text)),
            ((2048 + 4096) * 512, (1024 + 2048) * 512)
        );
    }

    #[test]
    fn parses_devices_per_interface_sorted_without_loopback() {
        let text = "wlan0: 1000 2 0 0 0 0 0 0 3000 3 0 0 0 0 0 0\n\
                    lo: 100 1 0 0 0 0 0 0 200 1 0 0 0 0 0 0\n\
                    eth0: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0";
        let devs = parse_net_devs(text);
        assert_eq!(
            devs.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>(),
            vec!["eth0", "wlan0"],
            "lo excluded, the rest name-sorted"
        );
        assert_eq!(devs[0], ("eth0".to_string(), 10u64, 20u64));
        assert_eq!(devs[1], ("wlan0".to_string(), 1000u64, 3000u64));
        // the sums ride the same parse
        assert_eq!(sum_devs(&parse_net_devs(text)), (1010, 3020));
    }

    #[test]
    fn parses_disks_per_device_sorted_whole_only() {
        let text = "   8       0 sda 100 0 2048 0 5 0 1024 0 0 0 0 0 0 0 0 0 0\n\
                    259       0 nvme0n1 200 0 4096 0 10 0 2048 0 0 0 0 0 0 0 0 0 0\n\
                    8       1 sda1 50 0 1024 0 3 0 512 0 0 0 0 0 0 0 0 0 0";
        let devs = parse_disk_devs(text);
        assert_eq!(
            devs.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>(),
            vec!["nvme0n1", "sda"],
            "partitions dropped, the rest name-sorted"
        );
        assert_eq!(
            devs[0],
            ("nvme0n1".to_string(), 4096u64 * 512, 2048u64 * 512)
        );
        assert_eq!(devs[1], ("sda".to_string(), 2048u64 * 512, 1024u64 * 512));
    }

    #[test]
    fn disk_names_sort_disks_from_partitions() {
        assert!(is_disk("sda"));
        assert!(!is_disk("sda1"));
        assert!(is_disk("nvme0n1"));
        assert!(!is_disk("nvme0n1p1"));
        assert!(is_disk("mmcblk0"));
        assert!(!is_disk("mmcblk0p2"));
        assert!(!is_disk("loop3"));
        assert!(!is_disk("zram0"));
        assert!(!is_disk("dm-0"));
    }

    #[test]
    fn parses_meminfo_into_buckets_that_close_to_total() {
        // the real shape of this machine's meminfo, with the prefix
        // traps present (SwapCached must not answer to Cached, nor
        // SlabUnreclaimable to Slab)
        let text = "MemTotal:       14868776 kB\n\
                    MemFree:         758992 kB\n\
                    MemAvailable:   10430340 kB\n\
                    Buffers:            2336 kB\n\
                    Cached:          9636296 kB\n\
                    SwapCached:            0 kB\n\
                    Shmem:             48716 kB\n\
                    Slab:              713164 kB\n\
                    SReclaimable:      435288 kB\n\
                    SUnreclaim:        277876 kB\n\
                    KernelStack:        17504 kB\n\
                    PageTables:         41612 kB\n\
                    AnonPages:       2742076 kB\n";
        let mem = parse_meminfo(text);
        assert_eq!(mem.total, 14868776u64 * 1024);
        assert_eq!(mem.apps, 2742076u64 * 1024);
        assert_eq!(mem.shared, 48716u64 * 1024);
        // buffers + cached - shmem - sreclaimable
        assert_eq!(mem.cache, (2336 + 9636296 - 48716 - 435288) as u64 * 1024);
        // slab - sreclaimable + stacks + page tables
        assert_eq!(mem.kernel, (713164 - 435288 + 17504 + 41612) as u64 * 1024);
        assert_eq!(mem.free, 758992u64 * 1024);
        assert!(mem.available <= mem.total, "headroom is never more ram");
        // the column closes: buckets plus other land on the total
        let sum = mem.apps + mem.shared + mem.cache + mem.kernel + mem.free + mem.other;
        assert_eq!(sum, mem.total);
    }

    /// A live vitals beat: uptime and cores are real, throughput is
    /// finite, pressure reads or reads as absent.
    #[test]
    fn a_live_stats_beat_is_sane() {
        let mut stats = Stats::new();
        let (vitals, cores) = stats.beat();
        assert!(vitals.uptime_secs > 0.);
        assert!(vitals.load[0] >= 0.);
        assert!(vitals.net_rx >= 0. && vitals.net_tx >= 0.);
        assert!(vitals.io_read >= 0. && vitals.io_write >= 0.);
        assert!(vitals.psi.iter().all(|p| p.is_none_or(|v| v >= 0.)));
        // a sensor may or may not exist here (the build container has
        // no hwmon); when it does it reads like a temperature
        assert!(vitals.cpu_temp.is_none_or(|t| (0. ..=150.).contains(&t)));
        assert!(vitals.procs_running >= 1, "this test itself is running");
        assert!(vitals.core_count >= 1);
        assert!(vitals.mem.total > 0);
        assert!(vitals.mem.available <= vitals.mem.total);
        // the first beat has no delta baseline: usage comes empty,
        // like the throughput rates
        assert!(cores.is_empty());
        // a second beat produces per-core usage (deltas exist now)
        let (_vitals, cores) = stats.beat();
        assert!(!cores.is_empty());
        assert!(cores.iter().all(|pct| (0. ..=100.).contains(pct)));
    }
}
