//! The icons, and picking the image of the size Windows asks for out of an
//! `.ico` file.

use super::look::Icon;

/// The app's own icon, for windows.
pub const APP: &[u8] = include_bytes!("../../icons/app.ico");

macro_rules! themed {
    ($name:literal) => {
        [
            include_bytes!(concat!("../../icons/", $name, "-light.ico")).as_slice(),
            include_bytes!(concat!("../../icons/", $name, "-dark.ico")).as_slice(),
        ]
    };
}

/// The `.ico` file for `icon`: white for a dark taskbar, dark for a light one.
pub fn file(icon: Icon, light_taskbar: bool) -> &'static [u8] {
    let files = match icon {
        Icon::Synced => themed!("synced"),
        Icon::Syncing => themed!("syncing"),
        Icon::Paused => themed!("paused"),
        Icon::Attention => themed!("attention"),
        Icon::Offline => themed!("offline"),
        Icon::Disconnected => themed!("disconnected"),
        Icon::SignIn => themed!("session-expired"),
    };
    files[usize::from(light_taskbar)]
}

/// The image in `file` for `size` pixels: the smallest that is at least as
/// large, or else the largest. `None` when it is no `.ico` file.
pub fn image(file: &[u8], size: u32) -> Option<&[u8]> {
    let word = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != 0 || word(2)? != 1 {
        return None;
    }
    let images = (0..usize::from(word(4)?)).map(|n| {
        let entry = 6 + 16 * n;
        // A width of 0 means 256.
        let width = match *file.get(entry)? {
            0 => 256,
            width => u32::from(width),
        };
        let (length, offset) = (long(entry + 8)? as usize, long(entry + 12)? as usize);
        Some((width, file.get(offset..offset.checked_add(length)?)?))
    });
    let images: Vec<(u32, &[u8])> = images.collect::<Option<_>>()?;
    let large = images
        .iter()
        .filter(|(w, _)| *w >= size)
        .min_by_key(|i| i.0);
    large
        .or_else(|| images.iter().max_by_key(|i| i.0))
        .map(|(_, bytes)| *bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICONS: [Icon; 7] = [
        Icon::Synced,
        Icon::Syncing,
        Icon::Paused,
        Icon::Attention,
        Icon::Offline,
        Icon::Disconnected,
        Icon::SignIn,
    ];

    /// The width an image says it has, a PNG or a bitmap.
    fn width(image: &[u8]) -> u32 {
        if image.starts_with(b"\x89PNG") {
            u32::from_be_bytes(image[16..20].try_into().unwrap())
        } else {
            u32::from_le_bytes(image[4..8].try_into().unwrap())
        }
    }

    #[test]
    fn every_icon_has_the_sizes_a_taskbar_asks_for() {
        for icon in ICONS {
            for light in [false, true] {
                for size in [16, 20, 24, 32, 40, 48] {
                    let image = image(file(icon, light), size).unwrap();
                    assert_eq!(width(image), size, "{icon:?} light={light}");
                }
            }
        }
        assert_eq!(width(image(APP, 256).unwrap()), 256);
    }

    #[test]
    fn a_size_between_takes_the_next_larger_image() {
        assert_eq!(width(image(APP, 28).unwrap()), 32);
        assert_eq!(width(image(APP, 1000).unwrap()), 256);
        assert!(image(b"not an icon", 16).is_none());
        assert!(image(&APP[..40], 16).is_none());
    }
}
