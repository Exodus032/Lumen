//! Atomic instructions for modules without shared memory. wasmi knows none of
//! the threads proposal, but compilers put them into programs that never
//! start a thread (ffmpeg.wasm). On a memory that no other thread sees, an
//! atomic access is a plain one: [`lowered`] writes the module anew with
//! plain loads and stores, and small functions for read-modify-write.

use std::collections::HashMap;

use wasmparser::{BinaryReaderError, Operator, Parser, Payload, TypeRef};

/// How an access goes: the number's type, and how much of it is in memory.
/// In the order of the opcodes: `i32`, `i64`, `i32` 8 and 16, `i64` 8, 16 and
/// 32 bits.
struct Width {
    wide: bool,
    /// Its power of two, for the alignment.
    align: u8,
    load: u8,
    store: u8,
}

const fn width(wide: bool, align: u8, load: u8, store: u8) -> Width {
    Width {
        wide,
        align,
        load,
        store,
    }
}

const WIDTHS: [Width; 7] = [
    width(false, 2, 0x28, 0x36),
    width(true, 3, 0x29, 0x37),
    width(false, 0, 0x2d, 0x3a),
    width(false, 1, 0x2f, 0x3b),
    width(true, 0, 0x31, 0x3c),
    width(true, 1, 0x33, 0x3d),
    width(true, 2, 0x35, 0x3e),
];

/// `add`, `sub`, `and`, `or` and `xor` of `i32` and `i64`.
const CHANGES: [[u8; 2]; 5] = [
    [0x6a, 0x7c],
    [0x6b, 0x7d],
    [0x71, 0x83],
    [0x72, 0x84],
    [0x73, 0x85],
];
const EXCHANGE: u8 = 5;
const COMPARE: u8 = 6;

const LOCAL_GET: u8 = 0x20;
const LOCAL_SET: u8 = 0x21;
const LOCAL_TEE: u8 = 0x22;
const END: u8 = 0x0b;

fn leb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn read_leb(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The functions that stand for read-modify-write, by operation, width and
/// the offset in the instruction.
struct Helpers {
    /// Index of the first.
    base: u32,
    known: HashMap<(u8, u8, u64), u32>,
    bodies: Vec<u8>,
    /// Which of the four types each has: `COMPARE` or not, `i64` or not.
    types: Vec<u32>,
}

impl Helpers {
    fn index(&mut self, op: u8, kind: u8, offset: u64) -> u32 {
        if let Some(&known) = self.known.get(&(op, kind, offset)) {
            return known;
        }
        let index = self.base + self.types.len() as u32;
        self.known.insert((op, kind, offset), index);
        let w = &WIDTHS[usize::from(kind)];
        let wide = usize::from(w.wide);
        self.types.push(u32::from(op == COMPARE) * 2 + wide as u32);
        let before = if op == COMPARE { 3 } else { 2 };
        let access = |out: &mut Vec<u8>, code: u8| {
            out.extend([code, w.align]);
            leb(out, offset);
        };
        // One local, for what was there before.
        let mut body = vec![1, 1, [0x7f, 0x7e][wide]];
        if op == COMPARE {
            body.extend([LOCAL_GET, 0]);
            access(&mut body, w.load);
            body.extend([LOCAL_TEE, before, LOCAL_GET, 1, [0x46, 0x51][wide]]);
            body.extend([0x04, 0x40, LOCAL_GET, 0, LOCAL_GET, 2]);
            access(&mut body, w.store);
            body.push(END);
        } else {
            body.extend([LOCAL_GET, 0, LOCAL_GET, 0]);
            access(&mut body, w.load);
            if op == EXCHANGE {
                body.extend([LOCAL_SET, before, LOCAL_GET, 1]);
            } else {
                let change = CHANGES[usize::from(op)][wide];
                body.extend([LOCAL_TEE, before, LOCAL_GET, 1, change]);
            }
            access(&mut body, w.store);
        }
        body.extend([LOCAL_GET, before, END]);
        leb(&mut self.bodies, body.len() as u64);
        self.bodies.extend(body);
        index
    }

    /// Plain instructions for the atomic one `code` (without its prefix).
    fn lower(&mut self, code: &[u8], out: &mut Vec<u8>) -> Option<()> {
        let mut at = 0;
        let op = u8::try_from(read_leb(code, &mut at)?).ok()?;
        let rest = &code[at..];
        match op {
            // `notify`: nobody waits.
            0x00 => out.extend([0x1a, 0x1a, 0x41, 0x00]),
            // `wait` traps on such a memory.
            0x01 | 0x02 => out.push(0x00),
            0x03 => {}
            0x10..=0x16 => {
                out.push(WIDTHS[usize::from(op - 0x10)].load);
                out.extend(rest);
            }
            0x17..=0x1d => {
                out.push(WIDTHS[usize::from(op - 0x17)].store);
                out.extend(rest);
            }
            0x1e..=0x4e => {
                let mut at = 0;
                // (Bit 6: the index of another memory follows.)
                if read_leb(rest, &mut at)? & 0x40 != 0 {
                    return None;
                }
                let offset = read_leb(rest, &mut at)?;
                let (op, kind) = ((op - 0x1e) / 7, (op - 0x1e) % 7);
                out.push(0x10);
                leb(out, self.index(op, kind, offset).into());
            }
            _ => return None,
        }
        Some(())
    }
}

/// `module` with plain instructions for the atomic ones; `None` if it has
/// none, or is broken in some way (which its error tells).
pub(crate) fn lowered(module: &[u8]) -> Option<Vec<u8>> {
    let found = scan(module).ok()??;
    let mut out = module.get(..8)?.to_vec();
    let section = |out: &mut Vec<u8>, id: u8, body: &[u8]| {
        out.push(id);
        leb(out, body.len() as u64);
        out.extend_from_slice(body);
    };
    // A vector of `count` items more, which are in `more`.
    let longer = |body: &[u8], count: usize, more: &[u8]| -> Option<Vec<u8>> {
        let mut at = 0;
        let had = read_leb(body, &mut at)?;
        let mut out = Vec::with_capacity(body.len() + more.len() + 5);
        leb(&mut out, had + count as u64);
        out.extend_from_slice(&body[at..]);
        out.extend_from_slice(more);
        Some(out)
    };
    let mut at = 8;
    while at < module.len() {
        let id = module[at];
        at += 1;
        let len = usize::try_from(read_leb(module, &mut at)?).ok()?;
        let body = module.get(at..at.checked_add(len)?)?;
        at += len;
        match id {
            1 => {
                // (address, number) and (address, expected, number), both
                // with the number that was there.
                let types: [&[u8]; 4] = [
                    &[0x60, 2, 0x7f, 0x7f, 1, 0x7f],
                    &[0x60, 2, 0x7f, 0x7e, 1, 0x7e],
                    &[0x60, 3, 0x7f, 0x7f, 0x7f, 1, 0x7f],
                    &[0x60, 3, 0x7f, 0x7e, 0x7e, 1, 0x7e],
                ];
                section(&mut out, id, &longer(body, 4, &types.concat())?);
            }
            3 => {
                let mut more = Vec::new();
                for &t in &found.helpers.types {
                    leb(&mut more, u64::from(found.types + t));
                }
                section(
                    &mut out,
                    id,
                    &longer(body, found.helpers.types.len(), &more)?,
                );
            }
            10 => {
                let mut code = Vec::with_capacity(found.code.len() + found.helpers.bodies.len());
                leb(&mut code, found.bodies + found.helpers.types.len() as u64);
                code.extend(&found.code);
                code.extend(&found.helpers.bodies);
                section(&mut out, id, &code);
            }
            _ => section(&mut out, id, body),
        }
    }
    Some(out)
}

struct Found {
    /// How many types there are.
    types: u32,
    bodies: u64,
    /// The function bodies, with their lengths.
    code: Vec<u8>,
    helpers: Helpers,
}

fn scan(module: &[u8]) -> Result<Option<Found>, BinaryReaderError> {
    let (mut types, mut functions) = (0u32, 0u32);
    let mut found: Option<Found> = None;
    let mut any = false;
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::TypeSection(section) => {
                for group in section {
                    types += group?.types().len() as u32;
                }
            }
            Payload::ImportSection(section) => {
                for import in section {
                    functions += u32::from(matches!(import?.ty, TypeRef::Func(_)));
                }
            }
            Payload::FunctionSection(section) => functions += section.count(),
            Payload::CodeSectionStart { count, size, .. } => {
                found = Some(Found {
                    types,
                    bodies: count.into(),
                    code: Vec::with_capacity(size as usize),
                    helpers: Helpers {
                        base: functions,
                        known: HashMap::new(),
                        bodies: Vec::new(),
                        types: Vec::new(),
                    },
                });
            }
            Payload::CodeSectionEntry(body) => {
                let Some(found) = &mut found else {
                    continue;
                };
                let range = body.range();
                let mut out = Vec::with_capacity(range.len());
                // What is not copied yet starts here.
                let mut from = range.start;
                let mut atomic: Option<usize> = None;
                let mut operators = body.get_operators_reader()?;
                loop {
                    let end = operators.eof();
                    let at = operators.original_position();
                    if let Some(start) = atomic.take() {
                        // (After its prefix.)
                        if found
                            .helpers
                            .lower(&module[start + 1..at], &mut out)
                            .is_none()
                        {
                            return Ok(None);
                        }
                        from = at;
                    }
                    if end {
                        break;
                    }
                    let operator: Operator = operators.read()?;
                    if module[at] == 0xfe {
                        any = true;
                        out.extend_from_slice(&module[from..at]);
                        atomic = Some(at);
                    }
                    drop(operator);
                }
                out.extend_from_slice(&module[from..range.end]);
                leb(&mut found.code, out.len() as u64);
                found.code.extend(out);
            }
            _ => {}
        }
    }
    Ok(found.filter(|_| any))
}
