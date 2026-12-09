//! Facts about this PC that settings depend on.

use crate::Oreyard;
use crate::error::Result;
use crate::server::CONFIG_FILE;

/// The least memory a server is given: below this, Minecraft hardly starts.
pub const MIN_MEMORY_MB: u32 = 1024;

/// How much memory this PC has in all, in megabytes, if it can be found out.
pub fn total_memory_mb() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        meminfo_mb("MemTotal:")
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Windows comes with the Windows step.
        None
    }
}

/// One line of `/proc/meminfo`, which reads like `MemTotal:       16303428 kB`, in megabytes.
#[cfg(target_os = "linux")]
fn meminfo_mb(key: &str) -> Option<u32> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = info
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()?;
    u32::try_from(kb / 1024).ok()
}

/// How much of this PC's memory is free for programs right now, in megabytes.
pub fn free_memory_mb() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        meminfo_mb("MemAvailable:")
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The most memory it's sensible to give one server: half of the PC's memory, so Minecraft
/// itself (the game, often on the same PC) and the system still have room.
pub fn max_server_memory_mb() -> Option<u32> {
    total_memory_mb().map(|total| (total / 2).max(MIN_MEMORY_MB))
}

impl Oreyard {
    /// Changes how much memory a server may use. Applies from its next start.
    pub fn set_memory(&self, name: &str, memory_mb: u32) -> Result<()> {
        let mut server = self.server(name)?;
        server.config.memory_mb = memory_mb.max(MIN_MEMORY_MB);
        server.config.save(&self.server_dir(name).join(CONFIG_FILE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_saved_with_a_floor() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();
        oreyard.set_memory("smp", 3072).unwrap();
        assert_eq!(oreyard.server("smp").unwrap().config.memory_mb, 3072);
        oreyard.set_memory("smp", 100).unwrap();
        assert_eq!(
            oreyard.server("smp").unwrap().config.memory_mb,
            MIN_MEMORY_MB
        );
    }

    #[test]
    fn this_pc_has_memory() {
        #[cfg(target_os = "linux")]
        assert!(total_memory_mb().is_some_and(|mb| mb > 256));
    }
}
