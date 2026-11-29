use super::{Answer, BTreeSet, Program, aarch64 as arm, x86_64 as x86};

const TEXT_RVA: u32 = 0x1000;
const PAGE_ALIGNMENT: u32 = 0x1000;
const FILE_ALIGNMENT: u32 = 0x200;
const IAT_OFFSET: u32 = 56;
const IMAGE_BASE: u64 = 0x0000_0001_4000_0000;

pub(in crate::ir) fn x86_64(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc1, // mov ecx, eax
        0x83, 0xf1, 0x01, // xor ecx, 1
        0x48, 0x83, 0xec, 0x28, // allocate Win64 shadow space and align rsp
        0xff, 0x15, 0, 0, 0, 0, // call qword [rip + IAT displacement]
        0x0f, 0x0b, // ud2 if ExitProcess returns
    ];
    let mut code = x86(program, entry, reachable, &startup)?;
    let data_rva = import_rva(code.len());
    let displacement = (data_rva + IAT_OFFSET) as i32 - (TEXT_RVA + 20) as i32;
    code[16..20].copy_from_slice(&displacement.to_le_bytes());
    Ok(image(0x8664, &code, data_rva))
}

pub(in crate::ir) fn aarch64(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
) -> Answer<Vec<u8>> {
    let startup = [
        0xd2800021, // mov x1, #1
        0xca010000, // eor x0, x0, x1
        0x90000010, // adrp x16, import page
        0xf9400210, // ldr x16, [x16, IAT offset]
        0xd63f0200, // blr x16
        0xd4200000, // brk if ExitProcess returns
    ];
    let mut code = arm::machine_code(program, entry, reachable, &[], &startup)?;
    let data_rva = import_rva(code.len() * 4);
    let pages = (data_rva - TEXT_RVA) / PAGE_ALIGNMENT;
    code[3] |= ((pages & 3) << 29) | ((pages >> 2) << 5);
    code[4] |= (IAT_OFFSET / 8) << 10;
    let code: Vec<u8> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    Ok(image(0xaa64, &code, data_rva))
}

fn aligned(length: u32, multiple: u32) -> u32 {
    length.div_ceil(multiple) * multiple
}

fn import_rva(code_size: usize) -> u32 {
    TEXT_RVA + aligned(code_size as u32, PAGE_ALIGNMENT)
}

fn import_data(rva: u32) -> Vec<u8> {
    let mut table = Vec::new();
    let lookup_rva = rva + 40;
    let iat_rva = rva + IAT_OFFSET;
    let dll_rva = rva + 72;
    let hint_name = rva + 86;
    for field in [lookup_rva, 0, 0, dll_rva, iat_rva] {
        table.extend(field.to_le_bytes());
    }
    table.extend([0; 20]); // terminating IMAGE_IMPORT_DESCRIPTOR
    for _ in 0..2 {
        table.extend(u64::from(hint_name).to_le_bytes());
        table.extend(0u64.to_le_bytes());
    }
    table.extend(b"KERNEL32.dll\0\0");
    debug_assert_eq!(table.len(), 86);
    table.extend(b"\0\0ExitProcess\0");
    table
}

fn image(machine: u16, code: &[u8], data_rva: u32) -> Vec<u8> {
    let mut data = import_data(data_rva);
    data.resize(aligned(data.len() as u32, 8) as usize, 0);
    let pointer_offset = data.len() as u16;
    data.extend((IMAGE_BASE + u64::from(TEXT_RVA)).to_le_bytes());

    let reloc_rva = data_rva + aligned(data.len() as u32, PAGE_ALIGNMENT);
    let mut relocations = Vec::new();
    relocations.extend(data_rva.to_le_bytes()); // page of the image-base pointer
    relocations.extend(12u32.to_le_bytes());
    relocations.extend((0xa000 | pointer_offset).to_le_bytes()); // IMAGE_REL_BASED_DIR64
    relocations.extend(0u16.to_le_bytes()); // IMAGE_REL_BASED_ABSOLUTE alignment

    let text_size = aligned(code.len() as u32, FILE_ALIGNMENT);
    let data_size = aligned(data.len() as u32, FILE_ALIGNMENT);
    let reloc_size = aligned(relocations.len() as u32, FILE_ALIGNMENT);
    let header_size = FILE_ALIGNMENT;
    let data_file = header_size + text_size;
    let reloc_file = data_file + data_size;
    let mut file = vec![0; 128];
    file[..2].copy_from_slice(b"MZ");
    file[60..64].copy_from_slice(&128u32.to_le_bytes());

    file.extend(b"PE\0\0");
    file.extend(machine.to_le_bytes());
    file.extend(3u16.to_le_bytes()); // NumberOfSections
    file.extend([0; 12]); // timestamp and COFF symbol table
    file.extend(240u16.to_le_bytes()); // SizeOfOptionalHeader (PE32+)
    file.extend(0x0022u16.to_le_bytes()); // executable, large-address aware

    let optional = file.len();
    file.extend(0x020bu16.to_le_bytes());
    file.extend([0; 2]); // linker version
    for value in [text_size, data_size + reloc_size, 0, TEXT_RVA, TEXT_RVA] {
        file.extend(value.to_le_bytes());
    }
    file.extend(IMAGE_BASE.to_le_bytes());
    file.extend(PAGE_ALIGNMENT.to_le_bytes());
    file.extend(FILE_ALIGNMENT.to_le_bytes());
    for field in [6u16, 2, 0, 0, 6, 2] {
        file.extend(field.to_le_bytes());
    }
    for value in [
        0,
        reloc_rva + PAGE_ALIGNMENT,
        header_size,
        0,
    ] {
        file.extend(value.to_le_bytes());
    }
    file.extend(3u16.to_le_bytes()); // IMAGE_SUBSYSTEM_WINDOWS_CUI
    file.extend(0x8160u16.to_le_bytes()); // ASLR, NX compatible, terminal server aware
    for size in [0x100000u64, 0x1000, 0x100000, 0x1000] {
        file.extend(size.to_le_bytes());
    }
    file.extend(0u32.to_le_bytes()); // LoaderFlags
    file.extend(16u32.to_le_bytes()); // NumberOfRvaAndSizes
    for index in 0..16 {
        let (base, size): (u32, u32) = match index {
            1 => (data_rva, 40), // imports
            5 => (reloc_rva, relocations.len() as u32),
            12 => (data_rva + IAT_OFFSET, 16),
            _ => (0, 0),
        };
        file.extend(base.to_le_bytes());
        file.extend(size.to_le_bytes());
    }
    debug_assert_eq!(file.len() - optional, 240);
    section(
        &mut file,
        *b".text\0\0\0",
        code.len() as u32,
        TEXT_RVA,
        text_size,
        header_size,
        0x60000020,
    );
    section(
        &mut file,
        *b".idata\0\0",
        data.len() as u32,
        data_rva,
        data_size,
        data_file,
        0xc0000040,
    );
    section(
        &mut file,
        *b".reloc\0\0",
        relocations.len() as u32,
        reloc_rva,
        reloc_size,
        reloc_file,
        0x42000040,
    );
    debug_assert!(file.len() <= header_size as usize);
    file.resize(header_size as usize, 0);
    file.extend(code);
    file.resize(data_file as usize, 0);
    file.extend(data);
    file.resize(reloc_file as usize, 0);
    file.extend(relocations);
    file.resize((reloc_file + reloc_size) as usize, 0);
    file
}

fn section(
    file: &mut Vec<u8>,
    name: [u8; 8],
    virtual_size: u32,
    address: u32,
    raw_size: u32,
    raw: u32,
    characteristics: u32,
) {
    file.extend(name);
    for value in [
        virtual_size,
        address,
        raw_size,
        raw,
        0,
        0,
        0,
        characteristics,
    ] {
        file.extend(value.to_le_bytes());
    }
}
