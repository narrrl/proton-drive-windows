//! Dialog templates (`DLGTEMPLATEEX`) built in memory, so a window needs no
//! resource script. Sizes are dialog units, which follow the font and with it
//! the display's scale.

/// The window classes of the controls used.
#[derive(Clone, Copy)]
pub enum Class {
    Button,
    Edit,
    Static,
    /// A list with columns, from the common controls.
    List,
}

impl Class {
    /// The classes of Windows itself go by a number, the others by name.
    fn put(self, out: &mut Vec<u8>) {
        let ordinal: u16 = match self {
            Class::Button => 0x80,
            Class::Edit => 0x81,
            Class::Static => 0x82,
            Class::List => return words(out, "SysListView32"),
        };
        out.extend(0xffffu16.to_le_bytes());
        out.extend(ordinal.to_le_bytes());
    }
}

#[derive(Clone, Copy)]
pub struct Rect(pub i16, pub i16, pub i16, pub i16);

pub struct Control<'a> {
    pub class: Class,
    pub id: u32,
    pub style: u32,
    pub ex_style: u32,
    pub at: Rect,
    pub text: &'a str,
}

const DS_SETFONT: u32 = 0x40;
const WS_CHILD_VISIBLE: u32 = 0x5000_0000;

fn words(out: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16().chain(Some(0)) {
        out.extend(unit.to_le_bytes());
    }
}

/// The template of a dialog `width` by `height` with `controls`. Windows reads
/// it as 32-bit words, so it is returned as such.
pub fn dialog(
    title: &str,
    style: u32,
    width: i16,
    height: i16,
    controls: &[Control<'_>],
) -> Vec<u32> {
    let mut out: Vec<u8> = Vec::new();
    out.extend(1u16.to_le_bytes()); // version
    out.extend(0xffffu16.to_le_bytes()); // an extended template
    out.extend(0u32.to_le_bytes()); // help id
    out.extend(0u32.to_le_bytes()); // extended style
    out.extend((style | DS_SETFONT).to_le_bytes());
    out.extend((controls.len() as u16).to_le_bytes());
    for side in [0, 0, width, height] {
        out.extend(side.to_le_bytes());
    }
    out.extend(0u16.to_le_bytes()); // no menu
    out.extend(0u16.to_le_bytes()); // the dialog class
    words(&mut out, title);
    out.extend(9u16.to_le_bytes()); // points
    out.extend(400u16.to_le_bytes()); // weight
    out.extend([0, 1]); // not italic, default character set
    words(&mut out, "Segoe UI");
    for control in controls {
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend(0u32.to_le_bytes()); // help id
        out.extend(control.ex_style.to_le_bytes());
        out.extend((control.style | WS_CHILD_VISIBLE).to_le_bytes());
        let Rect(x, y, w, h) = control.at;
        for side in [x, y, w, h] {
            out.extend(side.to_le_bytes());
        }
        out.extend(control.id.to_le_bytes());
        control.class.put(&mut out);
        words(&mut out, control.text);
        out.extend(0u16.to_le_bytes()); // no creation data
    }
    out.resize(out.len().next_multiple_of(4), 0);
    let (words, _) = out.as_chunks();
    words.iter().copied().map(u32::from_le_bytes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_starts_on_a_word_and_names_its_class() {
        let label = |text| Control {
            class: Class::Static,
            id: 0xdead_beef,
            style: 0,
            ex_style: 0,
            at: Rect(1, 2, 3, 4),
            text,
        };
        for texts in [["", "a"], ["ab", "abc"]] {
            let controls = texts.map(label);
            let template = dialog("T", 0, 100, 50, &controls);
            assert_eq!(template[0], 0xffff_0001);
            // The id is the sixth word of a control; its class follows.
            let at: Vec<usize> = (0..template.len())
                .filter(|&n| template[n] == 0xdead_beef)
                .collect();
            assert_eq!(at.len(), 2, "a control is not aligned");
            for n in at {
                assert_eq!(template[n + 1], 0x0082_ffff);
                assert_eq!(template[n - 2], 0x0002_0001);
            }
        }
    }
}
