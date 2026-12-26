pub const ICON_256_PNG: &[u8] = include_bytes!("../assets/pengj-env-256.png");

pub const ICON_32_PNG: &[u8] = include_bytes!("../assets/pengj-env-32.png");

#[cfg(test)]
mod tests {
    use super::{ICON_32_PNG, ICON_256_PNG};

    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

    fn read_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.len() < 24 || !bytes.starts_with(&PNG_MAGIC) {
            return None;
        }
        if &bytes[12..16] != b"IHDR" {
            return None;
        }
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        Some((width, height))
    }

    #[test]
    fn embedded_icon_256_has_valid_png_magic_and_dimensions() {
        assert!(!ICON_256_PNG.is_empty());
        assert!(ICON_256_PNG.starts_with(&PNG_MAGIC));
        assert_eq!(read_png_dimensions(ICON_256_PNG), Some((256, 256)));
    }

    #[test]
    fn embedded_icon_32_has_valid_png_magic_and_dimensions() {
        assert!(!ICON_32_PNG.is_empty());
        assert!(ICON_32_PNG.starts_with(&PNG_MAGIC));
        assert_eq!(read_png_dimensions(ICON_32_PNG), Some((32, 32)));
    }
}
