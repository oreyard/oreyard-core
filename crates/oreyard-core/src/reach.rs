//! Can friends reach a server? Asks it "are you there?" through the address they use.
//!
//! Minecraft's own server list does the same to show the number of players: it connects, says
//! it only wants to know the server's status, and gets a little JSON back. Asking through the
//! internet address goes all the way out to playit.gg and back in to this PC, so an answer
//! means the world, the tunnel and the address all work.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::Oreyard;

/// How long a server may take to answer, at each step.
const PATIENCE: Duration = Duration::from_secs(5);
/// A server's status is at most this long (Minecraft's own limit for text).
const LONGEST_STATUS: usize = 32_767 * 3;
/// Asking only for the status, a client may send this instead of its version's number.
const ANY_VERSION: i32 = -1;

/// How the way to a server looks from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The server answered through the address friends use.
    Works,
    /// It answers on this PC, but has no address on the internet (yet): only friends on the
    /// same Wi-Fi can join.
    WifiOnly,
    /// It answers on this PC, but not through its internet address.
    AddressSilent,
    /// This PC can't find the address: it has no internet, or playit.gg doesn't know it.
    AddressUnknown,
    /// It doesn't even answer on this PC: it's off, or still starting.
    ServerSilent,
}

impl Oreyard {
    /// Tries the way friends take to a server. Takes a few seconds when something's wrong.
    pub fn check_reach(&self, name: &str) -> Reach {
        if ask("127.0.0.1", self.server_port(name)).is_err() {
            return Reach::ServerSilent;
        }
        let playit = self.playit();
        if !playit.is_linked() {
            return Reach::WifiOnly;
        }
        let Some((host, port)) = playit.direct_address(name) else {
            return Reach::WifiOnly;
        };
        match ask(&host, port) {
            Ok(()) => Reach::Works,
            Err(Trouble::UnknownAddress) => Reach::AddressUnknown,
            Err(Trouble::Silent) => Reach::AddressSilent,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Trouble {
    UnknownAddress,
    Silent,
}

/// Is there a Minecraft server here? An address can stand for several (an old-style and a
/// new-style one); it's enough that one answers.
fn ask(host: &str, port: u16) -> Result<(), Trouble> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| Trouble::UnknownAddress)?;
    for address in addresses {
        let asked = TcpStream::connect_timeout(&address, PATIENCE)
            .and_then(|stream| ask_status(stream, host, port));
        if asked.is_ok() {
            return Ok(());
        }
    }
    Err(Trouble::Silent)
}

/// The questions and the answer, in Minecraft's own format: each packet starts with its
/// length, then a number for what it is.
fn ask_status(mut stream: TcpStream, host: &str, port: u16) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;

    let mut hello = Vec::new();
    write_number(&mut hello, 0); // "hello"
    write_number(&mut hello, ANY_VERSION);
    write_number(&mut hello, host.len() as i32);
    hello.extend(host.as_bytes());
    hello.extend(port.to_be_bytes());
    write_number(&mut hello, 1); // "I only want your status"
    let mut packets = Vec::new();
    write_number(&mut packets, hello.len() as i32);
    packets.extend(hello);
    packets.extend([1, 0]); // one byte long: "your status, please"
    stream.write_all(&packets)?;

    let length = read_number(&mut stream)?;
    if !(3..=LONGEST_STATUS).contains(&length) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut answer = vec![0; length];
    stream.read_exact(&mut answer)?;
    let mut rest = answer.as_slice();
    let kind = read_number(&mut rest)?;
    let _text_length = read_number(&mut rest)?;
    if kind == 0 && serde_json::from_slice::<serde_json::Value>(rest).is_ok() {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

/// Minecraft's numbers: seven bits to a byte, and the eighth says whether another follows.
fn write_number(to: &mut Vec<u8>, number: i32) {
    let mut left = number as u32;
    while left >= 0x80 {
        to.push((left as u8 & 0x7f) | 0x80);
        left >>= 7;
    }
    to.push(left as u8);
}

fn read_number(from: &mut impl Read) -> io::Result<usize> {
    let mut number = 0_u32;
    for shift in [0, 7, 14, 21, 28] {
        let mut byte = [0];
        from.read_exact(&mut byte)?;
        number |= u32::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(number as usize);
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::TcpListener;
    use std::thread;

    /// A stand-in server: takes one connection and answers it with `answer`.
    fn server(answer: &[u8]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answer = answer.to_vec();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let length = read_number(&mut stream).unwrap();
            // The hello, then the two bytes of the question.
            let mut asked = vec![0; length + 2];
            stream.read_exact(&mut asked).unwrap();
            assert_eq!(asked[length..], [1, 0]);
            stream.write_all(&answer).unwrap();
        });
        port
    }

    fn status(json: &str) -> Vec<u8> {
        let mut text = Vec::new();
        write_number(&mut text, 0);
        write_number(&mut text, json.len() as i32);
        text.extend(json.as_bytes());
        let mut packet = Vec::new();
        write_number(&mut packet, text.len() as i32);
        packet.extend(text);
        packet
    }

    #[test]
    fn numbers_are_written_as_minecraft_reads_them() {
        for (number, bytes) in [
            (0, &[0x00][..]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (25565, &[0xdd, 0xc7, 0x01]),
            (-1, &[0xff, 0xff, 0xff, 0xff, 0x0f]),
        ] {
            let mut written = Vec::new();
            write_number(&mut written, number);
            assert_eq!(written, bytes, "{number}");
            assert_eq!(
                read_number(&mut written.as_slice()).unwrap(),
                number as u32 as usize
            );
        }
        // One that never ends.
        assert!(read_number(&mut [0x80_u8; 9].as_slice()).is_err());
    }

    #[test]
    fn knows_a_server_from_something_else() {
        // Long enough for its length to take two bytes.
        let json = format!(r#"{{"description":"{}"}}"#, "a".repeat(300));
        assert_eq!(ask("127.0.0.1", server(&status(&json))), Ok(()));
        for nonsense in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], &[0xff; 6], &[]] {
            assert_eq!(
                ask("127.0.0.1", server(nonsense)),
                Err(Trouble::Silent),
                "{nonsense:?}"
            );
        }
    }

    #[test]
    fn says_what_is_wrong() {
        // Nobody listens on a port that was just given back.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert_eq!(ask("127.0.0.1", port), Err(Trouble::Silent));
        assert_eq!(ask("no such address", 1), Err(Trouble::UnknownAddress));

        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        let on_port = |port: u16| {
            fs::write(
                dir.join("server.properties"),
                format!("server-port={port}\n"),
            )
            .unwrap();
            oreyard.check_reach("smp")
        };
        assert_eq!(on_port(port), Reach::ServerSilent);
        assert_eq!(on_port(server(&status("{}"))), Reach::WifiOnly);
    }
}
