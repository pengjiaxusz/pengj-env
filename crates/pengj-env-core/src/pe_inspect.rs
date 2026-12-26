use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_INSPECT_BYTES: usize = 16 * 1024 * 1024;
const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const IMAGE_FILE_MACHINE_I386: u16 = 0x014C;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_MACHINE_ARM: u16 = 0x01C0;
const IMAGE_FILE_MACHINE_ARMNT: u16 = 0x01C4;
const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeMachine {
    X86,
    X86_64,
    Arm32,
    Arm64,
    Other(u16),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeSubsystem {
    WindowsGui,
    WindowsCui,
    Other(u16),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeMetadata {
    pub machine: PeMachine,
    pub subsystem: PeSubsystem,
    pub has_icon: bool,
}

impl Default for PeMetadata {
    fn default() -> Self {
        Self {
            machine: PeMachine::Unknown,
            subsystem: PeSubsystem::Unknown,
            has_icon: false,
        }
    }
}

#[must_use]
pub fn inspect_pe_file(path: &Path) -> PeMetadata {
    let Ok(file) = File::open(path) else {
        return PeMetadata::default();
    };
    let mut buf = Vec::new();
    let Ok(_) = file.take(MAX_INSPECT_BYTES as u64).read_to_end(&mut buf) else {
        return PeMetadata::default();
    };
    inspect_pe_bytes(&buf)
}

#[must_use]
pub fn inspect_pe_bytes(data: &[u8]) -> PeMetadata {
    if data.len() < 0x40 || &data[0..2] != b"MZ" {
        return PeMetadata::default();
    }
    let pe_offset = read_u32_le(data, 0x3C) as usize;
    if pe_offset + 24 > data.len() || &data[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return PeMetadata::default();
    }

    let coff_start = pe_offset + 4;
    let raw_machine = read_u16_le(data, coff_start);
    let machine = match raw_machine {
        0 => PeMachine::Unknown,
        IMAGE_FILE_MACHINE_I386 => PeMachine::X86,
        IMAGE_FILE_MACHINE_AMD64 => PeMachine::X86_64,
        IMAGE_FILE_MACHINE_ARM | IMAGE_FILE_MACHINE_ARMNT => PeMachine::Arm32,
        IMAGE_FILE_MACHINE_ARM64 => PeMachine::Arm64,
        other => PeMachine::Other(other),
    };
    let num_sections = read_u16_le(data, coff_start + 2) as usize;
    let opt_header_size = read_u16_le(data, coff_start + 16) as usize;
    let opt_start = coff_start + 20;
    if opt_header_size < 70 || opt_start + opt_header_size > data.len() {
        return PeMetadata::default();
    }

    let magic = read_u16_le(data, opt_start);
    let data_dir_offset = match magic {
        0x10B => opt_start + 96,
        0x20B => opt_start + 112,
        _ => return PeMetadata::default(),
    };

    let raw_subsystem = read_u16_le(data, opt_start + 68);
    let subsystem = match raw_subsystem {
        IMAGE_SUBSYSTEM_WINDOWS_GUI => PeSubsystem::WindowsGui,
        IMAGE_SUBSYSTEM_WINDOWS_CUI => PeSubsystem::WindowsCui,
        other => PeSubsystem::Other(other),
    };

    let sections_start = opt_start + opt_header_size;
    let has_icon = check_icon_resource(data, data_dir_offset, sections_start, num_sections);

    PeMetadata {
        machine,
        subsystem,
        has_icon,
    }
}

fn check_icon_resource(
    data: &[u8],
    data_dir_offset: usize,
    sections_start: usize,
    num_sections: usize,
) -> bool {
    let rsrc_dir_entry = data_dir_offset + 2 * 8;
    if rsrc_dir_entry + 8 > data.len() {
        return false;
    }
    let rsrc_rva = read_u32_le(data, rsrc_dir_entry);
    let rsrc_size = read_u32_le(data, rsrc_dir_entry + 4);
    if rsrc_rva == 0 || rsrc_size < 16 {
        return false;
    }

    let Some(rsrc_file_offset) = rva_to_offset(data, sections_start, num_sections, rsrc_rva) else {
        return false;
    };

    if rsrc_file_offset + 16 > data.len() {
        return false;
    }
    let named_count = read_u16_le(data, rsrc_file_offset + 12) as usize;
    let id_count = read_u16_le(data, rsrc_file_offset + 14) as usize;
    let total = named_count.saturating_add(id_count).min(256);

    let entries_start = rsrc_file_offset + 16;
    for i in 0..total {
        let entry_off = entries_start + i * 8;
        if entry_off + 8 > data.len() {
            break;
        }
        let name_or_id = read_u32_le(data, entry_off);
        if (name_or_id & 0x8000_0000) == 0 && (name_or_id == RT_ICON || name_or_id == RT_GROUP_ICON)
        {
            return true;
        }
    }
    false
}

fn rva_to_offset(
    data: &[u8],
    sections_start: usize,
    num_sections: usize,
    rva: u32,
) -> Option<usize> {
    for i in 0..num_sections.min(128) {
        let sec = sections_start + i * 40;
        if sec + 40 > data.len() {
            break;
        }
        let virtual_size = read_u32_le(data, sec + 8);
        let virtual_addr = read_u32_le(data, sec + 12);
        let raw_size = read_u32_le(data, sec + 16);
        let raw_ptr = read_u32_le(data, sec + 20);
        let span = virtual_size.max(raw_size);
        if rva >= virtual_addr && rva < virtual_addr.saturating_add(span) {
            return Some((raw_ptr + (rva - virtual_addr)) as usize);
        }
    }
    None
}

#[inline]
fn read_u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

#[inline]
fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

#[cfg(test)]
pub(crate) mod test_helpers {
    pub fn build_minimal_pe64(subsystem: u16, with_group_icon: bool) -> Vec<u8> {
        build_minimal_pe_with_machine(super::IMAGE_FILE_MACHINE_AMD64, subsystem, with_group_icon)
    }

    pub fn build_minimal_pe_with_machine(
        machine: u16,
        subsystem: u16,
        with_group_icon: bool,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[0] = b'M';
        buf[1] = b'Z';
        let pe_off: usize = 0x80;
        buf[0x3C..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());

        buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");

        let coff = pe_off + 4;
        let num_sections: u16 = if with_group_icon { 1 } else { 0 };
        let opt_size: u16 = 0xF0;
        buf[coff..coff + 2].copy_from_slice(&machine.to_le_bytes());
        buf[coff + 2..coff + 4].copy_from_slice(&num_sections.to_le_bytes());
        buf[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());

        let opt = coff + 20;
        buf[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        buf[opt + 68..opt + 70].copy_from_slice(&subsystem.to_le_bytes());

        if with_group_icon {
            let rsrc_dir = opt + 112 + 2 * 8;
            buf[rsrc_dir..rsrc_dir + 4].copy_from_slice(&0x2000u32.to_le_bytes());
            buf[rsrc_dir + 4..rsrc_dir + 8].copy_from_slice(&0x40u32.to_le_bytes());

            let sec = opt + opt_size as usize;
            buf[sec..sec + 5].copy_from_slice(b".rsrc");
            buf[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes());
            buf[sec + 12..sec + 16].copy_from_slice(&0x2000u32.to_le_bytes());
            buf[sec + 16..sec + 20].copy_from_slice(&0x100u32.to_le_bytes());
            buf[sec + 20..sec + 24].copy_from_slice(&0x280u32.to_le_bytes());

            let rsrc = 0x280;
            buf[rsrc + 14..rsrc + 16].copy_from_slice(&1u16.to_le_bytes());
            buf[rsrc + 16..rsrc + 20].copy_from_slice(&14u32.to_le_bytes());
        }

        buf
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::build_minimal_pe64;
    use super::*;

    #[test]
    fn parses_gui_and_cui_subsystems_and_icon_resource() {
        let gui_with_icon = build_minimal_pe64(IMAGE_SUBSYSTEM_WINDOWS_GUI, true);
        assert_eq!(
            inspect_pe_bytes(&gui_with_icon),
            PeMetadata {
                machine: PeMachine::X86_64,
                subsystem: PeSubsystem::WindowsGui,
                has_icon: true,
            }
        );

        let arm64_gui = test_helpers::build_minimal_pe_with_machine(
            IMAGE_FILE_MACHINE_ARM64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            true,
        );
        assert_eq!(
            inspect_pe_bytes(&arm64_gui),
            PeMetadata {
                machine: PeMachine::Arm64,
                subsystem: PeSubsystem::WindowsGui,
                has_icon: true,
            }
        );

        let cui_no_icon = build_minimal_pe64(IMAGE_SUBSYSTEM_WINDOWS_CUI, false);
        assert_eq!(
            inspect_pe_bytes(&cui_no_icon),
            PeMetadata {
                machine: PeMachine::X86_64,
                subsystem: PeSubsystem::WindowsCui,
                has_icon: false,
            }
        );

        assert_eq!(inspect_pe_bytes(b"not a pe file"), PeMetadata::default());
    }

    #[test]
    fn parses_pe32_with_rt_icon_and_handles_truncated_buffers_safely() {
        let mut buf = vec![0u8; 0x400];
        buf[0..2].copy_from_slice(b"MZ");
        let pe_off: usize = 0x80;
        buf[0x3C..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        buf[pe_off..pe_off + 4].copy_from_slice(b"PE  ");
        let coff = pe_off + 4;
        buf[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        let opt_size: u16 = 0xE0;
        buf[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());
        let opt = coff + 20;
        buf[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        buf[opt + 68..opt + 70].copy_from_slice(&IMAGE_SUBSYSTEM_WINDOWS_GUI.to_le_bytes());
        let rsrc_dir = opt + 96 + 2 * 8;
        buf[rsrc_dir..rsrc_dir + 4].copy_from_slice(&0x3000u32.to_le_bytes());
        buf[rsrc_dir + 4..rsrc_dir + 8].copy_from_slice(&0x40u32.to_le_bytes());
        let sec = opt + opt_size as usize;
        buf[sec..sec + 5].copy_from_slice(b".rsrc");
        buf[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes());
        buf[sec + 12..sec + 16].copy_from_slice(&0x3000u32.to_le_bytes());
        buf[sec + 16..sec + 20].copy_from_slice(&0x100u32.to_le_bytes());
        buf[sec + 20..sec + 24].copy_from_slice(&0x280u32.to_le_bytes());
        let rsrc = 0x280;
        buf[rsrc + 14..rsrc + 16].copy_from_slice(&1u16.to_le_bytes());
        buf[rsrc + 16..rsrc + 20].copy_from_slice(&RT_ICON.to_le_bytes());

        assert_eq!(
            inspect_pe_bytes(&buf),
            PeMetadata {
                machine: PeMachine::Unknown,
                subsystem: PeSubsystem::WindowsGui,
                has_icon: true,
            }
        );

        let mut bad_offset = vec![0u8; 0x44];
        bad_offset[0..2].copy_from_slice(b"MZ");
        bad_offset[0x3C..0x40].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
        assert_eq!(inspect_pe_bytes(&bad_offset), PeMetadata::default());
        assert_eq!(inspect_pe_bytes(&buf[..0x90]), PeMetadata::default());
    }
}
