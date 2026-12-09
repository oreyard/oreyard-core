//! The server's icon: the little picture next to its name in Minecraft's server list.
//!
//! Minecraft wants exactly a 64×64 PNG called `server-icon.png` in the server's folder. Any
//! picture is turned into that: cropped to a square from its middle, then scaled down.

use std::path::{Path, PathBuf};

use image::imageops::FilterType;

use crate::Oreyard;
use crate::error::{Error, Result};

/// The icon's file, in the server's folder.
pub const ICON_FILE: &str = "server-icon.png";
/// Minecraft shows only icons of exactly this size.
const ICON_SIZE: u32 = 64;

impl Oreyard {
    /// The server's icon file, if it has one.
    pub fn server_icon(&self, name: &str) -> Option<PathBuf> {
        let path = self.server_dir(name).join(ICON_FILE);
        path.is_file().then_some(path)
    }

    /// Makes `picture` (a PNG, JPG, GIF, WebP or BMP) the server's icon. Minecraft reads it
    /// when the server starts.
    pub fn set_server_icon(&self, name: &str, picture: &Path) -> Result<()> {
        self.server(name)?;
        let bad = || Error::BadPicture {
            path: picture.to_path_buf(),
        };
        let image = image::open(picture).map_err(|_| bad())?;
        // The biggest square in the middle, so a wide photo isn't squashed.
        let side = image.width().min(image.height());
        if side == 0 {
            return Err(bad());
        }
        let square = image.crop_imm(
            (image.width() - side) / 2,
            (image.height() - side) / 2,
            side,
            side,
        );
        let icon = square.resize_exact(ICON_SIZE, ICON_SIZE, FilterType::Lanczos3);
        let path = self.server_dir(name).join(ICON_FILE);
        icon.to_rgba8()
            .save_with_format(&path, image::ImageFormat::Png)
            .map_err(|source| Error::Write {
                path,
                source: std::io::Error::other(source),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_picture_becomes_a_64_pixel_square() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();
        assert_eq!(oreyard.server_icon("smp"), None);

        // A wide picture: red on the left, green in the middle, blue on the right.
        let mut wide = image::RgbImage::new(300, 100);
        for (x, _, pixel) in wide.enumerate_pixels_mut() {
            *pixel = match x {
                0..100 => image::Rgb([255, 0, 0]),
                100..200 => image::Rgb([0, 255, 0]),
                _ => image::Rgb([0, 0, 255]),
            };
        }
        let picture = temp.path().join("photo.jpg");
        wide.save(&picture).unwrap();

        oreyard.set_server_icon("smp", &picture).unwrap();
        let icon = image::open(oreyard.server_icon("smp").unwrap()).unwrap();
        assert_eq!((icon.width(), icon.height()), (ICON_SIZE, ICON_SIZE));
        // Only the middle (green) part was kept.
        let middle = icon.to_rgb8().get_pixel(32, 32).0;
        assert!(
            middle[1] > 200 && middle[0] < 60 && middle[2] < 60,
            "{middle:?}"
        );
    }

    #[test]
    fn a_file_that_isnt_a_picture_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let oreyard = Oreyard::at(temp.path());
        oreyard.create_test_server("smp").unwrap();
        let text = temp.path().join("notes.png");
        std::fs::write(&text, "not a picture").unwrap();
        assert!(matches!(
            oreyard.set_server_icon("smp", &text),
            Err(Error::BadPicture { .. })
        ));
        assert_eq!(oreyard.server_icon("smp"), None);
    }
}
