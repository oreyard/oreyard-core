//! Players' faces: the front of the head, cut out of their Minecraft skin.
//!
//! Only for servers in online mode. In offline mode anyone can use any name, so the account
//! with that name may well be a stranger's, and so would its face.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageFormat, RgbaImage};

use crate::Oreyard;
use crate::catalog::Catalog;
use crate::error::{Error, Result};

/// The folder of kept faces, in Oreyard's data folder.
const FACES_DIR: &str = "faces";
/// A face this old is fetched again: people change their skin now and then.
const FRESH_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// The width and height of a face in a skin, in pixels, if the skin is 64 pixels wide.
const FACE: u32 = 8;
/// And of the picture that's kept: big enough that its pixels stay sharp squares.
const PICTURE: u32 = 256;

impl Oreyard {
    /// The picture of a friend's face, if they have a bought account and the server is in
    /// online mode. It's fetched from Mojang once a day at most, and kept in between; without
    /// internet, the one from before does. Fetching takes a moment: don't wait for it.
    pub fn face(&self, server: &str, player: &str) -> Result<Option<PathBuf>> {
        let offline = self.server_property(server, "online-mode").as_deref() == Some("false");
        if offline {
            return Ok(None);
        }
        let Some(uuid) = self.friend_id(server, player).filter(|id| is_uuid(id)) else {
            return Ok(None);
        };
        let path = self.root().join(FACES_DIR).join(format!("{uuid}.png"));
        if is_fresh(&path) {
            return Ok(Some(path));
        }
        match Catalog::new().player_skin(&uuid) {
            Ok(Some(skin)) => match cut_out(&skin) {
                Some(face) => keep(&face, &path).map(|()| Some(path)),
                None => Ok(None),
            },
            Ok(None) => Ok(None),
            Err(_) if path.is_file() => Ok(Some(path)),
            Err(error) => Err(error),
        }
    }
}

/// Only hex digits and dashes, so it's safe as part of a file name and a web address.
fn is_uuid(id: &str) -> bool {
    id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn is_fresh(path: &Path) -> bool {
    let changed = fs::metadata(path).and_then(|file| file.modified());
    changed.is_ok_and(|time| {
        SystemTime::now()
            .duration_since(time)
            .is_ok_and(|age| age < FRESH_FOR)
    })
}

/// The face in a skin, or `None` if this isn't a skin.
fn cut_out(skin: &[u8]) -> Option<RgbaImage> {
    let skin = image::load_from_memory_with_format(skin, ImageFormat::Png).ok()?;
    let skin = skin.to_rgba8();
    // Skins are 64 by 64, or 64 by 32 in the old days.
    if skin.width() != 64 || (skin.height() != 64 && skin.height() != 32) {
        return None;
    }
    let mut face = imageops::crop_imm(&skin, 8, 8, FACE, FACE).to_image();
    // The face itself is never see-through, whatever the file says.
    face.pixels_mut().for_each(|pixel| pixel.0[3] = 255);
    // The second layer: hair, a hat, glasses. Old skins without one are solid there.
    let hat = imageops::crop_imm(&skin, 40, 8, FACE, FACE).to_image();
    if hat.pixels().any(|pixel| pixel.0[3] < 255) {
        imageops::overlay(&mut face, &hat, 0, 0);
    }
    Some(imageops::resize(
        &face,
        PICTURE,
        PICTURE,
        FilterType::Nearest,
    ))
}

/// Written to a side file and renamed, so nobody ever reads half a picture.
fn keep(face: &RgbaImage, path: &Path) -> Result<()> {
    let failed = |source| Error::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(failed)?;
    }
    let part = path.with_extension("png.part");
    DynamicImage::from(face.clone())
        .save_with_format(&part, ImageFormat::Png)
        .map_err(|error| failed(std::io::Error::other(error)))?;
    fs::rename(&part, path).map_err(failed)
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    const SKIN: Rgba<u8> = Rgba([200, 150, 100, 255]);
    const HAT: Rgba<u8> = Rgba([250, 0, 0, 255]);

    fn png(picture: RgbaImage) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut bytes, ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    /// A skin with a plain face, and a hat on the top half of it (or all over).
    fn skin(height: u32, hat_rows: u32) -> Vec<u8> {
        png(RgbaImage::from_fn(64, height, |x, y| match (x, y) {
            (8..16, 8..16) => SKIN,
            (40..48, 8..16) if y < 8 + hat_rows => HAT,
            _ => Rgba([0, 0, 0, 0]),
        }))
    }

    #[test]
    fn a_face_with_its_hat() {
        let face = cut_out(&skin(64, 4)).unwrap();
        assert_eq!(face.dimensions(), (PICTURE, PICTURE));
        assert_eq!(*face.get_pixel(5, 5), HAT);
        assert_eq!(*face.get_pixel(5, PICTURE - 5), SKIN);
    }

    #[test]
    fn a_solid_hat_layer_isnt_a_hat() {
        let face = cut_out(&skin(32, 8)).unwrap();
        assert_eq!(*face.get_pixel(5, 5), SKIN);
    }

    #[test]
    fn other_pictures_arent_skins() {
        assert!(cut_out(b"not a picture").is_none());
        assert!(cut_out(&png(RgbaImage::new(16, 16))).is_none());
    }

    #[test]
    fn offline_servers_have_no_faces() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(dir.join("server.properties"), "online-mode=false\n").unwrap();
        fs::write(
            dir.join("whitelist.json"),
            r#"[{"uuid": "853c80ef-3c37-49fd-aa49-938b674adae6", "name": "Riya"}]"#,
        )
        .unwrap();
        assert_eq!(oreyard.face("smp", "Riya").unwrap(), None);
        // Online, but not someone Oreyard knows the account of.
        fs::write(dir.join("server.properties"), "online-mode=true\n").unwrap();
        assert_eq!(oreyard.face("smp", "Kabir").unwrap(), None);
    }

    #[test]
    fn a_kept_face_is_used_without_internet() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        let id = "853c80ef-3c37-49fd-aa49-938b674adae6";
        fs::write(
            dir.join("whitelist.json"),
            format!(r#"[{{"uuid": "{id}", "name": "Riya"}}]"#),
        )
        .unwrap();
        let path = temp.path().join(FACES_DIR).join(format!("{id}.png"));
        keep(&cut_out(&skin(64, 0)).unwrap(), &path).unwrap();
        assert_eq!(oreyard.face("smp", "riya").unwrap(), Some(path));
    }

    #[test]
    #[ignore = "asks Mojang"]
    fn a_real_face() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(
            dir.join("whitelist.json"),
            r#"[{"uuid": "853c80ef-3c37-49fd-aa49-938b674adae6", "name": "jeb_"}]"#,
        )
        .unwrap();
        let path = oreyard.face("smp", "jeb_").unwrap().unwrap();
        assert_eq!(image::open(path).unwrap().width(), PICTURE);
    }
}
