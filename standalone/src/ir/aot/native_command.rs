use super::{Answer, Encoder, Width, ssa, verified_command::entry_abi, x86_code};
use crate::ir::{COMMAND_FAILED, COMMAND_PAYLOAD};
use std::collections::BTreeMap;

#[cfg(not(feature = "command-runtime"))]
const RUNNER: &[u8] = include_bytes!("native_command/runner.elf");
#[cfg(feature = "command-runtime")]
const RUNNER: &[u8] = b"";
const PAGE: usize = 4096;

pub(in crate::ir) fn emit(
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    link_template(RUNNER, module, descriptor, encoder)
}

pub(in crate::ir) fn link_template(
    template: &[u8],
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let mut runner = Elf::read(template)?;
    let invoke = runner.slot(b"amber-command-invoke-v1", 1, 5)?;
    let metadata = runner.slot(b"amber-command-metadata-v1", 3, 32)?;
    let dispatch = runner.slot(b"amber-command-dispatch-v1", 2, 0)?;
    let address = runner.address;
    let mut code = vec![0xe9, 0, 0, 0, 0]; // jump over effect trampolines
    let mut imports = BTreeMap::new();
    for (index, operation, arguments, optional) in module.command_operations() {
        imports.insert(index, code.len());
        trampoline(
            &mut code,
            address,
            dispatch.address,
            operation,
            arguments,
            optional,
        )?;
    }
    imports.insert(x86_code::FAILURE_IMPORT, code.len());
    trampoline(
        &mut code,
        address,
        dispatch.address,
        COMMAND_FAILED,
        0,
        false,
    )?;
    let entry = code.len();
    relative(&mut code, 1, address + 5, address + entry)?;
    let function = &module.functions[&module.entry];
    let words = function.returns.len();
    let startup = entry_abi(&mut code, function.parameters, words);
    let mut code = x86_code::emit_entry(module, code, &startup, &imports, Width::Word, encoder)?;
    let data = address + code.len();
    code.extend(descriptor);

    let mut jump = [0xe9, 0, 0, 0, 0];
    relative(&mut jump, 1, invoke.address + 5, address)?;
    runner.patch(invoke.offset, &jump)?;
    let size =
        u32::try_from(descriptor.len()).map_err(|_| "native command descriptor is too large")?;
    let mut copy = vec![0xb8]; // mov eax, size
    copy.extend(size.to_le_bytes());
    copy.extend([0x48, 0x85, 0xff, 0x74, 11]); // test rdi,rdi; je ret
    copy.extend([0x48, 0x8d, 0x35, 0, 0, 0, 0]); // lea rsi, [rip + descriptor]
    let next = copy.len();
    relative(&mut copy, next - 4, metadata.address + next, data)?;
    copy.extend([0x89, 0xc1, 0xf3, 0xa4, 0xc3]); // mov ecx,eax; rep movsb; ret
    runner.patch(metadata.offset, &copy)?;
    runner.append(&code)
}

fn trampoline(
    code: &mut Vec<u8>,
    base: usize,
    dispatch: usize,
    operation: i32,
    arguments: usize,
    optional: bool,
) -> Answer<()> {
    // Align the internal Amber stack for the System V call.
    code.extend([0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xe4, 0xf0]); // push rbp; mov rbp,rsp; and rsp,-16
    dispatch_call(code, base, dispatch, operation, arguments)?;
    if optional {
        let offset = (16 + arguments * 8) as u8;
        code.extend([0x48, 0x89, 0x45, offset]); // [rbp + offset] = option tag
        dispatch_call(code, base, dispatch, COMMAND_PAYLOAD, 0)?;
        code.extend([0x48, 0x89, 0x45, offset + 8]); // payload
    }
    code.extend([0xc9, 0xc3]); // leave; ret
    Ok(())
}

fn dispatch_call(
    code: &mut Vec<u8>,
    base: usize,
    dispatch: usize,
    operation: i32,
    arguments: usize,
) -> Answer<()> {
    code.extend([0x4c, 0x89, 0xe7, 0xbe]); // mov rdi,r12; mov esi, operation
    code.extend(operation.to_le_bytes());
    for (index, (load, clear)) in [
        ([0x48, 0x8b, 0x55], &[0x31, 0xd2][..]),
        ([0x48, 0x8b, 0x4d], &[0x31, 0xc9][..]),
        ([0x4c, 0x8b, 0x45], &[0x45, 0x31, 0xc0][..]),
    ]
    .into_iter()
    .enumerate()
    {
        if index < arguments {
            code.extend(load);
            code.push((8 + (arguments - index) * 8) as u8);
        } else {
            code.extend(clear);
        }
    }
    code.extend([0xe8, 0, 0, 0, 0]); // call runtime dispatch
    let next = code.len();
    relative(code, next - 4, base + next, dispatch)
}

fn relative(bytes: &mut [u8], slot: usize, next: usize, destination: usize) -> Answer<()> {
    let displacement = i32::try_from(destination as i64 - next as i64)
        .map_err(|_| "native runtime relocation exceeds rel32")?;
    bytes[slot..slot + 4].copy_from_slice(&displacement.to_le_bytes());
    Ok(())
}

struct Slot {
    offset: usize,
    address: usize,
}

struct Segment {
    offset: usize,
    address: usize,
    size: usize,
}

struct Elf {
    bytes: Vec<u8>,
    executable: Segment,
    note: usize,
    address: usize,
}

impl Elf {
    fn read(bytes: &[u8]) -> Answer<Self> {
        fn read<const N: usize>(bytes: &[u8], start: usize) -> Answer<[u8; N]> {
            bytes
                .get(start..start + N)
                .and_then(|slice| slice.try_into().ok())
                .ok_or("truncated native runtime ELF".into())
        }
        let word = |offset| read(bytes, offset).map(u16::from_le_bytes);
        let quad = |offset| {
            usize::try_from(u64::from_le_bytes(read(bytes, offset)?))
                .map_err(|_| "native runtime offset is too large".to_owned())
        };
        if !bytes.starts_with(b"\x7fELF\x02\x01") || word(18)? != 62 || word(54)? != 56 {
            return Err("invalid native command runtime ELF".into());
        }
        let headers = quad(32)?;
        let mut last = 0usize;
        let mut executable = None;
        let mut note = None;
        for index in 0..usize::from(word(56)?) {
            let at = headers
                .checked_add(index * 56)
                .ok_or("invalid native ELF header offset")?;
            match u32::from_le_bytes(read(bytes, at)?) {
                1 => {
                    let address = quad(at + 16)?;
                    let offset = quad(at + 8)?;
                    let size = quad(at + 32)?;
                    last = last.max(
                        address
                            .checked_add(quad(at + 40)?)
                            .ok_or("invalid native ELF segment")?,
                    );
                    if read::<4>(bytes, at + 4)? == [5, 0, 0, 0] {
                        executable = Some(Segment {
                            offset,
                            address,
                            size,
                        });
                    }
                }
                3 => return Err("the native command runtime must be statically linked".into()),
                4 => note = Some(at),
                _ => {}
            }
        }
        let address = align(last)?;
        Ok(Self {
            bytes: bytes.to_vec(),
            executable: executable.ok_or("native runtime has no executable segment")?,
            note: note.ok_or("native runtime has no spare note header")?,
            address,
        })
    }

    fn slot(&self, marker: &[u8], before: usize, bytes: usize) -> Answer<Slot> {
        let segment = &self.executable;
        let end = segment
            .offset
            .checked_add(segment.size)
            .ok_or("invalid native runtime text size")?;
        let text = self
            .bytes
            .get(segment.offset..end)
            .ok_or("truncated native runtime text")?;
        let mut matches = text
            .windows(marker.len())
            .enumerate()
            .filter(|(_, bytes)| *bytes == marker);
        let (index, _) = matches
            .next()
            .ok_or("native runtime link slot is missing")?;
        if matches.next().is_some() {
            return Err("duplicate native runtime link slot".into());
        }
        let index = index
            .checked_sub(before)
            .filter(|index| index + bytes <= text.len())
            .ok_or("native runtime link slot is outside text")?;
        Ok(Slot {
            offset: segment.offset + index,
            address: segment.address + index,
        })
    }

    fn patch(&mut self, at: usize, patch: &[u8]) -> Answer<()> {
        self.bytes
            .get_mut(at..at + patch.len())
            .ok_or("native runtime patch is outside ELF")?
            .copy_from_slice(patch);
        Ok(())
    }

    fn append(mut self, code: &[u8]) -> Answer<Vec<u8>> {
        let offset = align(self.bytes.len())?;
        self.bytes.resize(offset, 0);
        self.bytes.extend(code);
        let mut header = Vec::with_capacity(56);
        header.extend([1, 0, 0, 0, 5, 0, 0, 0]); // PT_LOAD, PF_R | PF_X
        for field in [
            offset,
            self.address,
            self.address,
            code.len(),
            code.len(),
            PAGE,
        ] {
            header.extend((field as u64).to_le_bytes());
        }
        self.patch(self.note, &header)?;
        // The old section directory has no entry for the new executable segment.
        self.bytes[40..48].fill(0);
        self.bytes[58..64].fill(0);
        Ok(self.bytes)
    }
}

fn align(value: usize) -> Answer<usize> {
    value
        .checked_add(PAGE - 1)
        .map(|value| value & !(PAGE - 1))
        .ok_or("native command exceeds ELF address space".into())
}
