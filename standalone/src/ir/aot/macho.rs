use super::{Answer, BTreeSet, Program, aarch64};
use sha2::{Digest, Sha256};

const IMAGE_BASE: u64 = 0x1_0000_0000;
const PAGE: usize = 16384;
const SIGN_PAGE: usize = 4096;
const IDENTIFIER: &[u8] = b"amber.program\0";
const DYLD: &[u8] = b"/usr/lib/dyld\0";
const LIB_SYSTEM: &[u8] = b"/usr/lib/libSystem.B.dylib\0";

pub(in crate::ir) fn executable(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
) -> Answer<Vec<u8>> {
    let prologue = [0xa9bf7bfd]; // save fp and the return address supplied by dyld
    let startup = [
        0xd2800021, // mov x1, #1
        0xca010000, // eor x0, x0, x1
        0xa8c17bfd, // restore fp and lr
        0xd65f03c0, // return to dyld with the exit status
    ];
    let instructions = aarch64::machine_code(program, entry, reachable, &prologue, &startup)?;
    let code: Vec<u8> = instructions
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    Ok(image(&code))
}

fn round(length: usize, alignment: usize) -> usize {
    length.div_ceil(alignment) * alignment
}

fn image(code: &[u8]) -> Vec<u8> {
    const HEADER: usize = 32;
    let dyld_size = round(12 + DYLD.len(), 8);
    let lib_size = round(24 + LIB_SYSTEM.len(), 8);
    let commands_size = 72 + 152 + 72 + 48 + 24 + dyld_size + lib_size + 24 + 16 + 24;
    let entry = round(HEADER + commands_size, 8);
    let text_size = round(entry + code.len(), PAGE);
    let signature_size = round(
        20 + 88 + IDENTIFIER.len() + text_size.div_ceil(SIGN_PAGE) * 32,
        16,
    );

    let mut file = Vec::new();
    numbers(
        &mut file,
        &[
            0xfeedfacf,
            0x0100000c,
            0,
            2,
            10,
            commands_size as u32,
            0x00200085,
            0,
        ],
    );
    segment(&mut file, b"__PAGEZERO", [0, IMAGE_BASE, 0, 0], 0, None);
    segment(
        &mut file,
        b"__TEXT",
        [IMAGE_BASE, text_size as u64, 0, text_size as u64],
        5,
        Some((entry, code.len())),
    );
    segment(
        &mut file,
        b"__LINKEDIT",
        [
            IMAGE_BASE + text_size as u64,
            round(signature_size, PAGE) as u64,
            text_size as u64,
            signature_size as u64,
        ],
        1,
        None,
    );
    numbers(&mut file, &[0x80000022, 48]); // LC_DYLD_INFO_ONLY: no rebases, bindings or exports
    file.extend([0; 40]);
    numbers(&mut file, &[0x32, 24, 1, 0x000b0000, 0x000b0000, 0]); // LC_BUILD_VERSION for macOS 11

    let start = file.len();
    numbers(&mut file, &[0x0e, dyld_size as u32, 12]); // LC_LOAD_DYLINKER
    file.extend(DYLD);
    file.resize(start + dyld_size, 0);

    let start = file.len();
    numbers(
        &mut file,
        &[0x0c, lib_size as u32, 24, 2, 0x00010000, 0x00010000],
    ); // LC_LOAD_DYLIB
    file.extend(LIB_SYSTEM);
    file.resize(start + lib_size, 0);

    numbers(&mut file, &[0x80000028, 24]); // LC_MAIN
    file.extend((entry as u64).to_le_bytes());
    file.extend(0u64.to_le_bytes());
    numbers(
        &mut file,
        &[0x1d, 16, text_size as u32, signature_size as u32],
    ); // LC_CODE_SIGNATURE
    numbers(&mut file, &[0x1b, 24]); // LC_UUID, derived from the machine code
    file.extend(&Sha256::digest(code)[..16]);

    debug_assert_eq!(file.len(), HEADER + commands_size);
    file.resize(entry, 0);
    file.extend(code);
    file.resize(text_size, 0);
    let signature = signature(&file);
    file.extend(signature);
    file.resize(text_size + signature_size, 0);
    file
}

fn segment(
    file: &mut Vec<u8>,
    name: &[u8],
    mapping: [u64; 4], // virtual address and length, then file offset and length
    protections: u32,
    code: Option<(usize, usize)>,
) {
    numbers(file, &[0x19, if code.is_some() { 152 } else { 72 }]); // LC_SEGMENT_64
    name_field(file, name);
    for value in mapping {
        file.extend(value.to_le_bytes());
    }
    numbers(
        file,
        &[protections, protections, u32::from(code.is_some()), 0],
    );
    if let Some((offset, length)) = code {
        name_field(file, b"__text");
        name_field(file, name);
        file.extend((mapping[0] + offset as u64).to_le_bytes());
        file.extend((length as u64).to_le_bytes());
        numbers(file, &[offset as u32, 2, 0, 0, 0x80000400, 0, 0, 0]);
    }
}

fn name_field(file: &mut Vec<u8>, name: &[u8]) {
    let start = file.len();
    file.extend(name);
    file.resize(start + 16, 0);
}

fn numbers(file: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        file.extend(value.to_le_bytes());
    }
}

fn signature(image: &[u8]) -> Vec<u8> {
    const DIRECTORY: u32 = 88;
    let hash_offset = DIRECTORY + IDENTIFIER.len() as u32;
    let pages = image.len().div_ceil(SIGN_PAGE) as u32;
    let length = hash_offset + pages * 32;
    let mut sig = Vec::new();
    for value in [0xfade0cc0u32, 20 + length, 1, 0, 20] {
        sig.extend(value.to_be_bytes());
    }
    for value in [
        0xfade0c02u32,
        length,
        0x20400,
        2,
        hash_offset,
        DIRECTORY,
        0,
        pages,
        image.len() as u32,
    ] {
        sig.extend(value.to_be_bytes());
    }
    sig.extend([32, 2, 0, 12]); // SHA-256 and 4096-byte page hashes
    sig.extend([0; 24]); // no special flags, scatter, team or large code limit
    for value in [0u64, image.len() as u64, 1] {
        sig.extend(value.to_be_bytes());
    }
    sig.extend(IDENTIFIER);
    for page in image.chunks(SIGN_PAGE) {
        sig.extend(Sha256::digest(page));
    }
    sig
}
