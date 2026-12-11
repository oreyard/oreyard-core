//! Players' faces, the front of the head, and their whole figure seen from the front, both cut
//! out of their Minecraft skin.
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
/// A whole player seen from the front, in a skin's pixels: arms, body and legs under the head.
pub const FIGURE: (u32, u32) = (16, 32);

/// Where the figure that goes with a face is kept: next to it.
pub fn figure_beside(face: &Path) -> PathBuf {
    face.with_extension("figure.png")
}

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
    let figure = figure_beside(path);
    if is_fresh(path) && figure.is_file() {
        return Ok(Some(path.to_path_buf()));
    }
    match fetch() {
        Ok(skin) => match skin.as_deref().and_then(cut_out) {
            Some((face, whole)) => {
                keep(&face, path)?;
                // Without the figure the face still does.
                let _ = keep(&whole, &figure);
                Ok(Some(path.to_path_buf()))
            }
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

/// The face in a skin and the whole figure, or `None` if this isn't a skin.
fn cut_out(skin: &[u8]) -> Option<(RgbaImage, RgbaImage)> {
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
    let face = imageops::resize(&face, PICTURE, PICTURE, FilterType::Nearest);
    let skin = match times {
        1 => skin,
        _ => imageops::resize(&skin, 64, height / times, FilterType::Nearest),
    };
    Some((face, figure(&skin)))
}

/// The whole player seen from the front, 16 by 32: the head, then the arms beside the body,
/// then the legs, each with its second layer (a jacket, sleeves, trousers) over it. `skin` is
/// 64 wide, and 64 or (in the old days) 32 high.
fn figure(skin: &RgbaImage) -> RgbaImage {
    let new_style = skin.height() == 64;
    // Thin arms ("Alex") are 3 pixels wide; the fourth column is empty then.
    let slim = (20..32).all(|y| skin.get_pixel(47, y).0[3] == 0);
    let arm = if slim { 3 } else { 4 };
    let mut figure = RgbaImage::new(FIGURE.0, FIGURE.1);
    // (where it is in the skin, its second layer, how big, where it goes, mirrored)
    let mut parts = vec![
        ((8, 8), Some((40, 8)), (8, 8), (4, 0), false),
        ((20, 20), Some((20, 36)), (8, 12), (4, 8), false),
        ((44, 20), Some((44, 36)), (arm, 12), (4 - arm, 8), false),
        ((4, 20), Some((4, 36)), (4, 12), (4, 20), false),
    ];
    if new_style {
        parts.push(((36, 52), Some((52, 52)), (arm, 12), (12, 8), false));
        parts.push(((20, 52), Some((4, 52)), (4, 12), (8, 20), false));
    } else {
        // Old skins have one arm and one leg: the other side is its mirror.
        parts.push(((44, 20), None, (arm, 12), (12, 8), true));
        parts.push(((4, 20), None, (4, 12), (8, 20), true));
    }
    for ((x, y), layer, (width, height), (to_x, to_y), mirrored) in parts {
        let mut part = imageops::crop_imm(skin, x, y, width, height).to_image();
        // The first layer is never see-through.
        part.pixels_mut().for_each(|pixel| pixel.0[3] = 255);
        // Old skins have a second layer only on the head, and some fill all of it.
        let layer = layer.filter(|_| new_style || (x, y) == (8, 8));
        if let Some((x, y)) = layer {
            let over = imageops::crop_imm(skin, x, y, width, height).to_image();
            if over.pixels().any(|pixel| pixel.0[3] < 255) {
                imageops::overlay(&mut part, &over, 0, 0);
            }
        }
        if mirrored {
            part = imageops::flip_horizontal(&part);
        }
        imageops::replace(&mut figure, &part, i64::from(to_x), i64::from(to_y));
    }
    figure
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
        let face = cut_out(&skin(64, 4)).unwrap().0;
        assert_eq!(face.dimensions(), (PICTURE, PICTURE));
        assert_eq!(*face.get_pixel(5, 5), HAT);
        assert_eq!(*face.get_pixel(5, PICTURE - 5), SKIN);
    }

    #[test]
    fn a_solid_hat_layer_isnt_a_hat() {
        let face = cut_out(&skin(32, 8)).unwrap().0;
        assert_eq!(*face.get_pixel(5, 5), SKIN);
    }

    #[test]
    fn a_skin_with_more_pixels() {
        let small = image::load_from_memory(&skin(64, 4)).unwrap().to_rgba8();
        let big = imageops::resize(&small, 256, 256, FilterType::Nearest);
        assert_eq!(cut_out(&png(big)), cut_out(&skin(64, 4)));
    }

    #[test]
    fn the_whole_figure() {
        // A shirt, sleeves over the right arm, and an old skin's one arm on both sides.
        let shirt = Rgba([10, 20, 200, 255]);
        let sleeve = Rgba([0, 200, 0, 255]);
        let new = png(RgbaImage::from_fn(64, 64, |x, y| match (x, y) {
            (20..28, 20..32) => shirt,
            (44..48, 36..48) if y < 40 => sleeve,
            _ => Rgba([0, 0, 0, 0]),
        }));
        let figure = cut_out(&new).unwrap().1;
        assert_eq!(figure.dimensions(), FIGURE);
        assert_eq!(*figure.get_pixel(8, 12), shirt);
        assert_eq!(*figure.get_pixel(1, 9), sleeve);
        // Under the sleeve, the arm: there's no colour, but it isn't a hole.
        assert_eq!(figure.get_pixel(1, 15).0[3], 255);

        let arm = Rgba([200, 100, 0, 255]);
        let old = png(RgbaImage::from_fn(64, 32, |x, y| match (x, y) {
            (44, 20..32) => arm,
            _ => Rgba([0, 0, 0, 255]),
        }));
        let figure = cut_out(&old).unwrap().1;
        assert_eq!(*figure.get_pixel(0, 10), arm);
        assert_eq!(*figure.get_pixel(15, 10), arm);
    }

    #[test]
    fn a_figure_with_thin_arms() {
        let slim = png(RgbaImage::from_fn(64, 64, |x, y| match (x, y) {
            (44..47, 20..32) => SKIN,
            _ => Rgba([0, 0, 0, 0]),
        }));
        let figure = cut_out(&slim).unwrap().1;
        assert_eq!(figure.get_pixel(0, 10).0[3], 0);
        assert_eq!(*figure.get_pixel(1, 10), SKIN);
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
        let (face, figure) = cut_out(&skin(64, 0)).unwrap();
        keep(&face, &path).unwrap();
        keep(&figure, &figure_beside(&path)).unwrap();
        assert_eq!(oreyard.face("smp", "Riya").unwrap(), Some(path));
    }

    #[test]
    fn an_old_face_does_when_there_is_no_internet() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("face.png");
        let no_internet = || Err(Error::NoDataDir);
        assert!(kept_or_fetched(&path, no_internet).is_err());
        keep(&cut_out(&skin(64, 0)).unwrap().0, &path).unwrap();
        keep(&cut_out(&skin(64, 0)).unwrap().1, &figure_beside(&path)).unwrap();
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
        let (face, figure) = cut_out(&skin(64, 0)).unwrap();
        keep(&face, &path).unwrap();
        keep(&figure, &figure_beside(&path)).unwrap();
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
        assert_eq!(image::open(&tlauncher).unwrap().width(), PICTURE);
        let figure = image::open(figure_beside(&tlauncher)).unwrap();
        assert_eq!((figure.width(), figure.height()), FIGURE);
        assert_eq!(oreyard.face("smp", "zzq_no_such_91").unwrap(), None);
    }
}
