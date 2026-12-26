use wasmparser::{ExternalKind, FuncValidatorAllocations, Operator, Parser, Payload, TypeRef, ValidPayload, Validator, WasmFeatures};

pub const BUDGET: u32 = 16 << 20;
pub const FUNCTION_MAX: u64 = 4 << 20;
pub const WASM_STACK: usize = 24 << 20;
pub const THREAD_STACK: usize = 28 << 20;
pub const COUNTER: &str = "ego:depth";
pub const TOO_DEEP: &str = "this contract's calls are nested too deep";

const TYPE: u8 = 1;
const FUNCTION: u8 = 3;
const GLOBAL: u8 = 6;
const EXPORT: u8 = 7;
const CODE: u8 = 10;

fn leb(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn sleb(out: &mut Vec<u8>, mut v: i32) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0) {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    leb(out, body.len() as u32);
    out.extend_from_slice(body);
}

fn grown(old: &[u8], count: u32, added: u32, entries: &[u8]) -> Vec<u8> {
    let head = old.iter().position(|b| b & 0x80 == 0).map_or(old.len(), |i| i + 1);
    let mut out = Vec::with_capacity(old.len() + entries.len() + 5);
    leb(&mut out, count + added);
    out.extend_from_slice(&old[head..]);
    out.extend_from_slice(entries);
    out
}

fn weights(wasm: &[u8]) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    let mut validator = Validator::new_with_features(WasmFeatures::all());
    let mut spare = FuncValidatorAllocations::default();
    for part in Parser::new(0).parse_all(wasm) {
        let part = part.map_err(|e| e.to_string())?;
        if let ValidPayload::Func(func, body) = validator.payload(&part).map_err(|e| e.to_string())? {
            let mut v = func.into_validator(std::mem::take(&mut spare));
            let mut reader = body.get_binary_reader();
            v.read_locals(&mut reader).map_err(|e| e.to_string())?;
            let (mut tallest, mut ops) = (0u64, 0u64);
            for item in body.get_operators_reader().map_err(|e| e.to_string())?.into_iter_with_offsets() {
                let (op, at) = item.map_err(|e| e.to_string())?;
                v.op(at, &op).map_err(|e| e.to_string())?;
                tallest = tallest.max(v.operand_stack_height() as u64);
                ops += 1;
            }
            out.push(256 + 32 * (v.len_locals() as u64 + tallest) + 16 * ops);
            spare = v.into_allocations();
        }
    }
    Ok(out)
}

pub fn counted(wasm: &[u8]) -> Result<Vec<u8>, String> {
    let weights = weights(wasm)?;
    if weights.is_empty() {
        return Ok(wasm.to_vec());
    }
    if weights.iter().any(|w| *w > FUNCTION_MAX) {
        return Err("a function in this contract is too large".into());
    }
    let (mut types, mut imported, mut own, mut globals) = (0u32, 0u32, 0u32, 0u32);
    for part in Parser::new(0).parse_all(wasm) {
        match part.map_err(|e| e.to_string())? {
            Payload::TypeSection(list) => {
                for group in list {
                    types += group.map_err(|e| e.to_string())?.types().count() as u32;
                }
            }
            Payload::ImportSection(list) => {
                for item in list {
                    match item.map_err(|e| e.to_string())?.ty {
                        TypeRef::Func(_) => imported += 1,
                        TypeRef::Global(_) => globals += 1,
                        _ => {}
                    }
                }
            }
            Payload::FunctionSection(list) => own = list.count(),
            Payload::GlobalSection(list) => globals += list.count(),
            _ => {}
        }
    }
    let (enter, leave) = (imported + own, imported + own + 1);

    let mut entry = vec![0x7f, 0x01, 0x41, 0x00, 0x0b];
    let mut out = wasm[..8].to_vec();
    let mut code = Vec::new();
    let mut at = 0usize;
    let mut has_global = false;
    for part in Parser::new(0).parse_all(wasm) {
        let part = part.map_err(|e| e.to_string())?;
        if let Payload::CodeSectionEntry(body) = &part {
            let weight = weights[at] as u32;
            at += 1;
            let mut new = Vec::with_capacity(body.range().len() + 16);
            let mut from = body.range().start;
            let mut ops = body.get_operators_reader().map_err(|e| e.to_string())?;
            while !ops.eof() {
                let (op, start) = ops.read_with_offset().map_err(|e| e.to_string())?;
                let nested = match op {
                    Operator::Call { function_index } => function_index >= imported,
                    Operator::CallIndirect { .. } => true,
                    Operator::CallRef { .. }
                    | Operator::ReturnCall { .. }
                    | Operator::ReturnCallIndirect { .. }
                    | Operator::ReturnCallRef { .. } => return Err("this kind of call is not supported".into()),
                    _ => false,
                };
                if nested {
                    let end = ops.original_position();
                    new.extend_from_slice(&wasm[from..start]);
                    for (index, bytes) in [(enter, start..end), (leave, 0..0)] {
                        new.push(0x41);
                        sleb(&mut new, weight as i32);
                        new.push(0x10);
                        leb(&mut new, index);
                        new.extend_from_slice(&wasm[bytes]);
                    }
                    from = end;
                }
            }
            new.extend_from_slice(&wasm[from..body.range().end]);
            leb(&mut code, new.len() as u32);
            code.extend_from_slice(&new);
            if at == weights.len() {
                let mut g = Vec::new();
                leb(&mut g, globals);
                let mut start = vec![0x00, 0x23];
                start.extend_from_slice(&g);
                start.extend_from_slice(&[0x20, 0x00, 0x6a, 0x24]);
                start.extend_from_slice(&g);
                start.push(0x23);
                start.extend_from_slice(&g);
                start.push(0x41);
                sleb(&mut start, BUDGET as i32);
                start.extend_from_slice(&[0x4b, 0x04, 0x40, 0x00, 0x0b, 0x0b]);
                let mut stop = vec![0x00, 0x23];
                stop.extend_from_slice(&g);
                stop.extend_from_slice(&[0x20, 0x00, 0x6b, 0x24]);
                stop.extend_from_slice(&g);
                stop.push(0x0b);
                let mut all = Vec::with_capacity(code.len() + 64);
                leb(&mut all, own + 2);
                all.extend_from_slice(&code);
                for body in [start, stop] {
                    leb(&mut all, body.len() as u32);
                    all.extend_from_slice(&body);
                }
                section(&mut out, CODE, &all);
            }
            continue;
        }
        let Some((id, range)) = part.as_section() else { continue };
        if id == 0 || id == CODE {
            if id == CODE && !has_global {
                section(&mut out, GLOBAL, &grown(&[0], 0, 1, &entry));
                has_global = true;
            }
            continue;
        }
        if matches!(id, EXPORT | 8 | 9 | 12) && !has_global {
            section(&mut out, GLOBAL, &grown(&[0], 0, 1, &entry));
            has_global = true;
        }
        let old = &wasm[range];
        match part {
            Payload::TypeSection(list) => section(&mut out, TYPE, &grown(old, list.count(), 1, &[0x60, 0x01, 0x7f, 0x00])),
            Payload::FunctionSection(list) => {
                let mut more = Vec::new();
                leb(&mut more, types);
                leb(&mut more, types);
                section(&mut out, FUNCTION, &grown(old, list.count(), 2, &more));
            }
            Payload::GlobalSection(list) => {
                section(&mut out, GLOBAL, &grown(old, list.count(), 1, &std::mem::take(&mut entry)));
                has_global = true;
            }
            Payload::ExportSection(list) => {
                let mut more = Vec::new();
                leb(&mut more, COUNTER.len() as u32);
                more.extend_from_slice(COUNTER.as_bytes());
                more.push(ExternalKind::Global as u8);
                leb(&mut more, globals);
                section(&mut out, EXPORT, &grown(old, list.count(), 1, &more));
            }
            _ => section(&mut out, id, old),
        }
    }
    Ok(out)
}
