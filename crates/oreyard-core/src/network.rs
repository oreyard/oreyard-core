//! The address friends type into Minecraft to reach a server on this PC.

use std::net::{IpAddr, UdpSocket};

use crate::Oreyard;

/// Minecraft's usual port. With it, the address needs no `:port` at the end.
pub const DEFAULT_PORT: u16 = 25565;

/// This PC's address on the local network (e.g. `192.168.1.7`), which friends on the same
/// Wi-Fi can use.
///
/// It asks the system which of its addresses it would use to reach the internet. "Connecting"
/// a UDP socket only picks a route; no data is sent. 192.0.2.1 is an address reserved for
/// examples, so nothing ever answers there anyway.
pub fn local_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

impl Oreyard {
    /// The port a server listens on (`server-port` in `server.properties`).
    pub fn server_port(&self, name: &str) -> u16 {
        self.server_property(name, "server-port")
            .and_then(|port| port.trim().parse().ok())
            .unwrap_or(DEFAULT_PORT)
    }

    /// The address friends on the same network type into Minecraft, e.g. `192.168.1.7` or
    /// `192.168.1.7:25570`. `None` without a network.
    pub fn lan_address(&self, name: &str) -> Option<String> {
        let ip = local_address()?;
        Some(with_port(&ip.to_string(), self.server_port(name)))
    }

    /// Is the server in offline mode (players without a bought account can join)?
    pub fn is_offline(&self, name: &str) -> bool {
        self.server_property(name, "online-mode").as_deref() == Some("false")
    }
}

/// Adds `:port` unless it's Minecraft's usual one, which players never have to type.
pub fn with_port(host: &str, port: u16) -> String {
    if port == DEFAULT_PORT {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn port_comes_from_the_settings() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.server_dir("smp");
        fs::create_dir_all(&dir).unwrap();
        // No server.properties yet: Minecraft's default.
        assert_eq!(oreyard.server_port("smp"), DEFAULT_PORT);
        assert!(!oreyard.is_offline("smp"));

        fs::write(
            dir.join("server.properties"),
            "server-port=25570\nonline-mode=false\n",
        )
        .unwrap();
        assert_eq!(oreyard.server_port("smp"), 25570);
        assert!(oreyard.is_offline("smp"));
    }

    #[test]
    fn usual_port_is_left_out() {
        assert_eq!(with_port("192.168.1.7", 25565), "192.168.1.7");
        assert_eq!(with_port("192.168.1.7", 25570), "192.168.1.7:25570");
    }

    #[test]
    fn local_address_is_never_loopback() {
        // Depends on the machine's network, so only what must always hold is checked.
        if let Some(ip) = local_address() {
            assert!(!ip.is_loopback());
        }
    }
}
