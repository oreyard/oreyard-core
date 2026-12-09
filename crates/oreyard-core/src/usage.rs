//! How hard this PC is working, and how much of that is the server: processors (CPU), memory,
//! and how fast its drives read and write. Read through `sysinfo`, which works the same on
//! Linux and Windows.

use std::collections::HashSet;
use std::time::Instant;

use sysinfo::{DiskRefreshKind, Disks, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// The whole PC, at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PcUsage {
    /// How busy its processors are, from 0 to 100.
    pub cpu: f32,
    pub memory_used_mb: u32,
    pub memory_total_mb: u32,
    /// How fast its drives read and write, in bytes a second.
    pub disk_read: f32,
    pub disk_write: f32,
}

/// One program (a server's Java), at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessUsage {
    /// Its share of all the PC's processors, from 0 to 100.
    pub cpu: f32,
    /// What it holds in memory.
    pub memory_mb: u32,
}

/// Takes readings. CPU use is measured between two readings, so keep one monitor and read it
/// every few seconds: the first reading's CPU numbers are 0.
pub struct Monitor {
    system: System,
    /// How many processors the PC has: one program's use is counted per processor.
    cpus: f32,
    disks: Option<Disks>,
    /// When the last reading was taken, to turn bytes read since then into a speed.
    last_read: Option<Instant>,
}

impl Monitor {
    /// `None` if this system can't be measured.
    pub fn new() -> Option<Monitor> {
        let system = System::new().ok()?;
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
        Some(Monitor {
            system,
            cpus,
            disks: Disks::new_with_refreshed_list().ok(),
            last_read: None,
        })
    }

    /// The PC now, and each of these programs (by process ID), in the same order: `None`
    /// for one that has ended.
    pub fn read(&mut self, pids: &[u32]) -> (PcUsage, Vec<Option<ProcessUsage>>) {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        let ids: Vec<Pid> = pids.iter().map(|&pid| Pid::from_u32(pid)).collect();
        if !ids.is_empty() {
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&ids),
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
        }
        let (disk_read, disk_write) = self.disk_speed();
        let pc = PcUsage {
            cpu: self.system.global_cpu_usage().clamp(0., 100.),
            memory_used_mb: mb(self.system.used_memory()),
            memory_total_mb: mb(self.system.total_memory()),
            disk_read,
            disk_write,
        };
        let processes = ids
            .iter()
            .map(|&id| {
                self.system.process(id).map(|process| ProcessUsage {
                    cpu: (process.cpu_usage() / self.cpus).clamp(0., 100.),
                    memory_mb: mb(process.memory()),
                })
            })
            .collect();
        (pc, processes)
    }
}

impl Monitor {
    /// Bytes read and written a second since the last reading, over all drives. Parts of one
    /// drive mounted in several places (`/` and `/boot`) count once each, by their name.
    fn disk_speed(&mut self) -> (f32, f32) {
        let now = Instant::now();
        let since = self.last_read.replace(now).map(|last| now - last);
        let Some(disks) = self.disks.as_mut() else {
            return (0., 0.);
        };
        disks.refresh_specifics(false, DiskRefreshKind::nothing().with_io_usage());
        let Some(secs) = since
            .map(|since| since.as_secs_f32())
            .filter(|&secs| secs > 0.)
        else {
            return (0., 0.);
        };
        let mut seen = HashSet::new();
        let (mut read, mut written) = (0u64, 0u64);
        for disk in disks.iter() {
            if seen.insert(disk.name().to_os_string()) {
                let usage = disk.usage();
                read += usage.read_bytes;
                written += usage.written_bytes;
            }
        }
        (read as f32 / secs, written as f32 / secs)
    }
}

fn mb(bytes: u64) -> u32 {
    u32::try_from(bytes / (1024 * 1024)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_pc_and_a_program() {
        let mut monitor = Monitor::new().expect("this PC can be measured");
        // This test program itself is a program using some memory.
        let (pc, programs) = monitor.read(&[std::process::id(), u32::MAX]);
        assert!(pc.memory_total_mb > 0 && pc.memory_used_mb <= pc.memory_total_mb);
        assert!(programs[0].is_some_and(|me| me.memory_mb > 0));
        assert_eq!(programs[1], None);
        // Speeds need two readings; the first is zero, never negative or broken.
        assert_eq!((pc.disk_read, pc.disk_write), (0., 0.));
        let (pc, _) = monitor.read(&[]);
        assert!(pc.disk_read >= 0. && pc.disk_write >= 0.);
    }
}
