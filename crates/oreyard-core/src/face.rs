//! Players' faces: the front of the head, cut out of their Minecraft skin.
//!
//! Where the skin comes from depends on the server:
//! - In online mode everyone has a bought account, so it comes from Mojang, by the account's
//!   ID. It's always the right one.
//! - In offline mode players only have a name. TLauncher keeps its players' skins by name, so
//!   it's asked first, and then Mojang. Nothing proves that a name is really theirs: someone
//!   else may have an account with it, and then it's that person's face.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageFormat, RgbaImage};

use crate::Oreyard;
use crate::catalog::Catalog;
use crate::error::{Error, Result};
use crate::players::valid_player_name;

/// The folder of kept faces, in Oreyard's data folder.
const FACES_DIR: &str = "faces";
/// A face this old is fetched again: people change their skin now and then.
const FRESH_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// The width and height of a face in a skin, in pixels, if the skin is 64 pixels wide.
const FACE: u32 = 8;
/// And of the picture that's kept: big enough that its pixels stay sharp squares.
const PICTURE: u32 = 256;

impl Oreyard {
    /// The picture of a friend's face, or `None` if no skin of theirs is known. It's fetched
    /// once a day at most, and kept in between; without internet, the one from before does.
    /// Fetching can take seconds: don't wait for it.
    pub fn face(&self, server: &str, player: &str) -> Result<Option<PathBuf>> {
        if !valid_player_name(player) {
            return Ok(None);
        }
        let faces = self.root().join(FACES_DIR);
        let catalog = Catalog::new();
        if self.server_property(server, "online-mode").as_deref() == Some("false") {
            let file = format!("name-{}.png", player.to_lowercase());
            return kept_or_fetched(&faces.join(file), || {
                if let Some(skin) = catalog.tlauncher_skin(player)? {
                    return Ok(Some(skin));
                }
                match catalog.lookup_player(player)? {
                    Some((_, uuid)) => catalog.player_skin(&uuid),
                    None => Ok(None),
                }
            });
        }
        match self.friend_id(server, player).filter(|id| is_uuid(id)) {
            Some(uuid) => kept_or_fetched(&faces.join(format!("{uuid}.png")), || {
                catalog.player_skin(&uuid)
            }),
            None => Ok(None),
        }
    }
}

/// The face at `path` if it's from today, or else a new one out of the skin `fetch` gets.
fn kept_or_fetched(
    path: &Path,
    fetch: impl FnOnce() -> Result<Option<Vec<u8>>>,
) -> Result<Option<PathBuf>> {
    if is_fresh(path) {
        return Ok(Some(path.to_path_buf()));
    }
    match fetch() {
        Ok(skin) => match skin.as_deref().and_then(cut_out) {
            Some(face) => keep(&face, path).map(|()| Some(path.to_path_buf())),
            None => Ok(None),
        },
        Err(_) if path.is_file() => Ok(Some(path.to_path_buf())),
        Err(error) => Err(error),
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
    // Skins are 64 by 64, or 64 by 32 in the old days. TLauncher also has ones that are two,
    // four or more times that.
    let (width, height) = skin.dimensions();
    let times = width / 64;
    if times == 0 || width % 64 != 0 || (height != width && height * 2 != width) {
        return None;
    }
    let side = FACE * times;
    let mut face = imageops::crop_imm(&skin, side, side, side, side).to_image();
    // The face itself is never see-through, whatever the file says.
    face.pixels_mut().for_each(|pixel| pixel.0[3] = 255);
    // The second layer: hair, a hat, glasses. Old skins without one are solid there.
    let hat = imageops::crop_imm(&skin, 5 * side, side, side, side).to_image();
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
    fn a_skin_with_more_pixels() {
        let small = image::load_from_memory(&skin(64, 4)).unwrap().to_rgba8();
        let big = imageops::resize(&small, 256, 256, FilterType::Nearest);
        assert_eq!(cut_out(&png(big)), cut_out(&skin(64, 4)));
    }

    #[test]
    fn other_pictures_arent_skins() {
        assert!(cut_out(b"not a picture").is_none());
        assert!(cut_out(&png(RgbaImage::new(16, 16))).is_none());
    }

    #[test]
    fn nobody_is_asked_about_a_stranger() {
        // Online mode, and not on the list: their account isn't known.
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();
        assert_eq!(oreyard.face("smp", "Kabir").unwrap(), None);
        assert_eq!(oreyard.face("smp", "../../Kabir").unwrap(), None);
    }

    #[test]
    fn an_offline_server_keeps_faces_by_name() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(dir.join("server.properties"), "online-mode=false\n").unwrap();
        let path = temp.path().join(FACES_DIR).join("name-riya.png");
        keep(&cut_out(&skin(64, 0)).unwrap(), &path).unwrap();
        assert_eq!(oreyard.face("smp", "Riya").unwrap(), Some(path));
    }

    #[test]
    fn an_old_face_does_when_there_is_no_internet() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("face.png");
        let no_internet = || Err(Error::NoDataDir);
        assert!(kept_or_fetched(&path, no_internet).is_err());
        keep(&cut_out(&skin(64, 0)).unwrap(), &path).unwrap();
        let yesterday = SystemTime::now() - FRESH_FOR * 2;
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(yesterday))
            .unwrap();
        assert_eq!(
            kept_or_fetched(&path, no_internet).unwrap(),
            Some(path.clone())
        );
        // With internet again, but the account has no skin anymore.
        assert_eq!(kept_or_fetched(&path, || Ok(None)).unwrap(), None);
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
    #[ignore = "asks Mojang and TLauncher"]
    fn real_faces() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        let dir = oreyard.create_test_server("smp").unwrap();
        fs::write(
            dir.join("whitelist.json"),
            r#"[{"uuid": "853c80ef-3c37-49fd-aa49-938b674adae6", "name": "jeb_"}]"#,
        )
        .unwrap();
        let mojang = oreyard.face("smp", "jeb_").unwrap().unwrap();
        assert_eq!(image::open(mojang).unwrap().width(), PICTURE);

        fs::write(dir.join("server.properties"), "online-mode=false\n").unwrap();
        let tlauncher = oreyard.face("smp", "Steve").unwrap().unwrap();
        assert_eq!(image::open(tlauncher).unwrap().width(), PICTURE);
        assert_eq!(oreyard.face("smp", "zzq_no_such_91").unwrap(), None);
    }
}
