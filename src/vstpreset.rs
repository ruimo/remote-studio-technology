//! Inspect the instrument class and saved state in a VST3 preset container.

/// Check a portable preset basename, with no directories or control characters.
pub fn valid_file_name(name: &str) -> bool {
    name.len() <= 255
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '|' | '?' | '*' | '"')
        })
        && name.rsplit_once('.').is_some_and(|(stem, extension)| {
            !stem.trim().is_empty() && extension.eq_ignore_ascii_case("vstpreset")
        })
}

/// The plug-in-owned state chunks, independent of the file name and metadata.
pub struct PresetState<'a> {
    pub class_id: &'a str,
    component: &'a [u8],
    controller: Option<&'a [u8]>,
}

impl<'a> PresetState<'a> {
    /// Read the class ID and state from a version 1 VST3 preset.
    pub fn read(bytes: &'a [u8]) -> Option<Self> {
        const HEADER_SIZE: usize = 48;
        const ENTRY_SIZE: usize = 20;
        let header = bytes.get(..HEADER_SIZE)?;
        if &header[..8] != b"VST3\x01\0\0\0" {
            return None;
        }
        let class_id = std::str::from_utf8(&header[8..40]).ok()?;
        if !class_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let list_offset = offset(&header[40..])?;
        let body = bytes.get(HEADER_SIZE..list_offset)?;
        let list = bytes.get(list_offset..)?;
        if list.get(..4)? != b"List" {
            return None;
        }
        let count = u32::from_le_bytes(list.get(4..8)?.try_into().ok()?) as usize;
        let entries = list.get(8..)?.get(..count.checked_mul(ENTRY_SIZE)?)?;
        let mut component = None;
        let mut controller = None;
        for entry in entries.chunks_exact(ENTRY_SIZE) {
            let state = match &entry[..4] {
                b"Comp" => &mut component,
                b"Cont" => &mut controller,
                _ => continue,
            };
            let start = offset(&entry[4..12])?.checked_sub(HEADER_SIZE)?;
            let size = offset(&entry[12..])?;
            let chunk = body.get(start..start.checked_add(size)?)?;
            if state.replace(chunk).is_some() {
                return None;
            }
        }
        Some(Self {
            class_id,
            component: component?,
            controller,
        })
    }

    /// Compare the class ID and exact saved state, ignoring metadata and chunk order.
    pub fn matches(&self, other: &Self) -> bool {
        self.class_id.eq_ignore_ascii_case(other.class_id)
            && self.component == other.component
            && self.controller == other.controller
    }
}

fn offset(bytes: &[u8]) -> Option<usize> {
    usize::try_from(i64::from_le_bytes(bytes.try_into().ok()?)).ok()
}
