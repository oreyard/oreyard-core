//! Facts about this PC that settings depend on.

use sysinfo::System;

use crate::Oreyard;
use crate::error::Result;
use crate::server::CONFIG_FILE;

/// The least memory a server is given: below this, Minecraft hardly starts.
pub const MIN_MEMORY_MB: u32 = 1024;

/// How much memory this PC has in all, in megabytes, if it can be found out.
pub fn total_memory_mb() -> Option<u32> {
    megabytes(memory()?.total_memory())
}

/// How much of this PC's memory is free for programs right now, in megabytes.
pub fn free_memory_mb() -> Option<u32> {
    megabytes(memory()?.available_memory())
}

/// The PC's memory, read now.
fn memory() -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_memory();
    Some(system)
}

fn megabytes(bytes: u64) -> Option<u32> {
    u32::try_from(bytes / (1024 * 1024)).ok()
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
        let total = total_memory_mb().unwrap();
        assert!(total > 256);
        assert!(free_memory_mb().is_some_and(|free| free > 0 && free < total));
    }
}
