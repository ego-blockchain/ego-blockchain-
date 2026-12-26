use ego_vm::{call_on, contract_address_for, deploy_on, ContractSource, ContractState, ExecEnv};
use rayon::prelude::*;
use std::collections::HashMap;

#[derive(Default)]
struct Mem {
    code: HashMap<String, Vec<u8>>,
    states: HashMap<String, ContractState>,
}

impl ContractSource for Mem {
    fn code(&self, a: &str) -> Option<Vec<u8>> {
        self.code.get(a).cloned()
    }
    fn state(&self, a: &str) -> ContractState {
        self.states.get(a).cloned().unwrap_or_default()
    }
}

fn env(h: u64, fuel: u64) -> ExecEnv {
    ExecEnv {
        block_height: h,
        timestamp: 1_700_000_000 + h as i64,
        fuel,
        allow_transfers: false,
        #[cfg(feature = "strict-field")]
        strict: std::env::var("RULES").as_deref() == Ok("mainnet"),
    }
}

const IMPORTED: &str = r#"(module
  (import "env" "storage_get" (func (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "storage_set" (func (param i32 i32 i32 i32 i32 i32)))
  (import "env" "storage_del" (func (param i32 i32 i32 i32)))
  (import "env" "events_emit" (func (param i32 i32 i32 i32)))
  (import "env" "blake3_hash" (func (param i32 i32 i32)))
  (import "env" "sys_caller" (func (param i32) (result i32)))
  (import "env" "sys_block_height" (func (result i64)))
  (import "env" "sys_timestamp" (func (result i64)))
  (import "env" "sys_contract_addr" (func (param i32) (result i32)))
  (import "env" "ego20_balance_get" (func (param i32 i32) (result i64)))
  (import "env" "ego20_balance_set" (func (param i32 i32 i64 i64)))
  (import "env" "urego_assert" (func (param i32))))"#;

const EXPORTS: &str = r#"(module
  (memory (export "memory") 1)
  (func (export "init"))
  (func (export "a") (param i32 i64) (result i32) i32.const 0)
  (func (export "b") (param f32 f64) (result f64) f64.const 0)
  (func (export "c") (result i64) i64.const 0))"#;

fn bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out
}

fn random(seed: u64) -> Option<Vec<u8>> {
    let data = bytes(seed, 512 + (seed as usize % 8) * 2048);
    let mut u = arbitrary::Unstructured::new(&data);
    let mut c = wasm_smith::Config::default();
    c.available_imports = Some(wat::parse_str(IMPORTED).unwrap());
    if seed % 5 != 0 {
        c.exports = Some(wat::parse_str(EXPORTS).unwrap());
        c.allow_start_export = seed % 7 == 0;
    }
    c.max_imports = 20;
    c.max_memories = if seed % 11 == 0 { 3 } else { 1 };
    c.memory64_enabled = seed % 13 == 0;
    c.relaxed_simd_enabled = seed % 3 == 0;
    c.simd_enabled = seed % 2 == 0;
    c.tail_call_enabled = seed % 4 == 0;
    c.gc_enabled = seed % 97 == 0;
    c.exceptions_enabled = seed % 89 == 0;
    c.threads_enabled = seed % 83 == 0;
    c.bulk_memory_enabled = true;
    c.reference_types_enabled = true;
    c.max_memory32_bytes = 300 * 65536;
    wasm_smith::Module::new(c, &mut u).ok().map(|m| m.to_bytes())
}

fn play(name: &str, code: &[u8], calls: &[(&str, Vec<u8>)], out: &mut String) {
    use std::fmt::Write;
    let (addr, _) = contract_address_for("egot1alice", code);
    let mut m = Mem::default();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        deploy_on(&m, code, "egot1alice", &7u64.to_le_bytes(), env(1, 5_000_000))
    }));
    let Ok(done) = done else {
        writeln!(out, "{name} deploy PANIC").unwrap();
        return;
    };
    match done {
        Err(e) => {
            writeln!(out, "{name} deploy refused {:?}", e.to_string()).unwrap();
            if code.len() < 9 {
                return;
            }
            m.code.insert(addr.clone(), code.to_vec());
        }
        Ok(fx) => {
            writeln!(out, "{name} deploy ok {} {:?} {:?} {:?}", fx.result.ru_used, fx.result.events, state(&fx.state), fx.manifest.map(|x| x.code_hash)).unwrap();
            m.code.insert(addr.clone(), fx.code);
            m.states.insert(addr.clone(), fx.state);
        }
    }
    for (i, (f, args)) in calls.iter().enumerate() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            call_on(&m, &addr, "egot1bob", f, args, env(2 + i as u64, 1_000_000))
        }));
        match r {
            Err(_) => writeln!(out, "{name} {f} PANIC").unwrap(),
            Ok(Err(e)) => writeln!(out, "{name} {f} refused {:?}", e.to_string()).unwrap(),
            Ok(Ok(fx)) => {
                let st: Vec<_> = fx.states.iter().map(|(a, s)| (a.clone(), state(s))).collect();
                writeln!(out, "{name} {f} {} {} {:?} {} {:?} {st:?}", fx.result.success, fx.result.ru_used, fx.result.error, hex::encode(&fx.result.return_val), fx.result.events).unwrap();
                m.states.extend(fx.states);
            }
        }
    }
}

fn state(s: &ContractState) -> String {
    let t = format!("{s:?}");
    if t.len() > 400 { format!("{}~{}", t.len(), sum(t.as_bytes())) } else { t }
}

fn sum(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, x| (h ^ *x as u64).wrapping_mul(0x100_0000_01b3))
}

const HAND: &[(&str, &str)] = &[
    ("unreachable", "unreachable"),
    ("div0", "(drop (i32.div_s (i32.const 1) (i32.const 0)))"),
    ("overflow", "(drop (i32.div_s (i32.const 0x80000000) (i32.const -1)))"),
    ("oob", "(drop (i32.load (i32.const 0x7fffffff)))"),
    ("oobfill", "(memory.fill (i32.const 65000) (i32.const 1) (i32.const 1000))"),
    ("loop", "(loop $l (br $l))"),
    ("deep", "(call $f)"),
    ("nullcall", "(call_indirect (i32.const 0))"),
    ("badcall", "(call_indirect (i32.const 99))"),
    ("trunc", "(drop (i32.trunc_f32_s (f32.const nan)))"),
    ("grow", "(drop (memory.grow (i32.const 1000)))"),
    ("growok", "(drop (memory.grow (i32.const 100)))"),
    ("tablegrow", "(drop (table.grow (ref.null func) (i32.const 200000)))"),
    ("tail", "(return_call $f)"),
    ("relaxed", "(drop (f32x4.relaxed_madd (v128.const f32x4 1 2 3 4) (v128.const f32x4 1 2 3 4) (v128.const f32x4 1 2 3 4)))"),
    ("atomic", "(drop (i32.atomic.rmw.add (i32.const 0) (i32.const 1)))"),
    ("fill", "(memory.fill (i32.const 0) (i32.const 7) (i32.const 60000)) (memory.copy (i32.const 10) (i32.const 0) (i32.const 5000))"),
];

const RAW: &[(&str, &str)] = &[
    ("mem64", r#"(module (memory (export "memory") i64 1) (func (export "init")) (func (export "go") (i64.store (i64.const 8) (i64.const 1))))"#),
    ("twomem", r#"(module (memory (export "memory") 1) (memory 1) (func (export "init")) (func (export "go")))"#),
    ("bigtable", r#"(module (table 9000000 funcref) (func (export "init")) (func (export "go")))"#),
    ("bigmem", r#"(module (memory (export "memory") 300) (func (export "init")) (func (export "go")))"#),
    ("nostate", r#"(module (func (export "init")))"#),
    ("noinit", r#"(module (func (export "go")))"#),
    ("badimport", r#"(module (import "env" "nothing" (func)) (func (export "init")))"#),
    ("badsig", r#"(module (import "env" "sys_caller" (func)) (func (export "init")))"#),
    ("start", r#"(module (func $s unreachable) (start $s) (func (export "init")))"#),
    ("shared", r#"(module (memory (export "memory") 1 2 shared) (func (export "init")) (func (export "go")))"#),
    ("gcstruct", r#"(module (type $t (struct (field i32))) (func (export "init")) (func (export "go") (drop (struct.new $t (i32.const 1)))))"#),
    ("extern", r#"(module (func (export "init")) (func (export "go") (param externref)))"#),
    ("exn", r#"(module (tag $e) (func (export "init")) (func (export "go") (throw $e)))"#),
    ("custompage", r#"(module (memory 1 (pagesize 1)) (func (export "init")))"#),
    ("wide", r#"(module (func (export "init")) (func (export "go") (i64.add128 (i64.const 1) (i64.const 1) (i64.const 1) (i64.const 1)) drop drop))"#),
    ("extconst", r#"(module (global i32 (i32.add (i32.const 1) (i32.const 2))) (func (export "init")) (func (export "go")))"#),
    ("dataoob", r#"(module (memory (export "memory") 1) (data (i32.const 65535) "abc") (func (export "init")))"#),
    ("elemoob", r#"(module (table 1 funcref) (func $f) (elem (i32.const 1) $f) (func (export "init")))"#),
    ("texterror", "(module (func (export \"init\") (nonsense)))"),
];

const DEPTH: &[(&str, &str)] = &[
    ("depth-small", r#"(module (func $f (param i32) (if (local.get 0) (then (call $f (i32.sub (local.get 0) (i32.const 1))))))
        (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#),
    ("depth-wide", r#"(module (func $f (param i32 i64 i64 i64 i64) (result i64)
        (if (result i64) (local.get 0)
          (then (i64.add (i64.mul (local.get 1) (local.get 2)) (i64.add (i64.xor (local.get 3) (local.get 4))
            (call $f (i32.sub (local.get 0) (i32.const 1)) (local.get 2) (local.get 3) (local.get 4) (local.get 1)))))
          (else (i64.const 5))))
        (func (export "init")) (func (export "go") (param i32) (result i64) (call $f (local.get 0) (i64.const 1) (i64.const 2) (i64.const 3) (i64.const 4))))"#),
];

const COUNTER: &str = r#"contract Counter {
    pub fn init() {
        storage.set("count", 0);
    }
    pub fn bump() {
        let v: u64 = storage.get_u64("count");
        storage.set("count", v + 1);
    }
    pub fn count() -> u64 {
        return storage.get_u64("count");
    }
}"#;

fn main() {
    let arg = |i: usize| -> u64 { std::env::args().nth(i).unwrap().parse().unwrap() };
    let (first, last) = (arg(1), arg(2));
    std::panic::set_hook(Box::new(|_| {}));
    let go = |k: usize| vec![("go", vec![]); k];
    let mut out = String::new();
    for (name, body) in HAND.iter().filter(|_| first == 1) {
        let text = format!(
            r#"(module (memory (export "memory") 1) (table 2 funcref) (type $v (func)) (func $f (call $f))
            (func (export "init")) (func $go (export "go") {body}) (func (export "named_go") (call $go)))"#
        );
        let calls = [("go", vec![]), ("named_go", vec![]), ("missing", vec![])];
        match wat::parse_str(&text) {
            Ok(b) => play(name, &b, &calls, &mut out),
            Err(e) => out.push_str(&format!("{name} NOT BUILT {e}\n")),
        }
        play(&format!("{name}-text"), text.as_bytes(), &calls, &mut out);
    }
    for (name, text) in RAW.iter().filter(|_| first == 1) {
        match wat::parse_str(text) {
            Ok(b) => play(name, &b, &go(1), &mut out),
            Err(_) => out.push_str(&format!("{name} NOT BUILT\n")),
        }
        play(&format!("{name}-text"), text.as_bytes(), &go(1), &mut out);
    }
    if first == 1 {
        let depths: Vec<(&str, Vec<u8>)> = (1..=60u32).map(|k| ("go", (k * 1000).to_le_bytes().to_vec())).collect();
        for (name, text) in DEPTH {
            play(name, &wat::parse_str(text).unwrap(), &depths, &mut out);
        }
    }
    match urego_compiler::compile(COUNTER) {
        Ok(c) => play("counter", &c, &[("bump", vec![]), ("bump", vec![]), ("count", vec![])], &mut out),
        Err(e) => out.push_str(&format!("counter NOT BUILT {e:?}\n")),
    }
    print!("{out}");
    let seeds: Vec<u64> = (first..=last).collect();
    for part in seeds.chunks(250) {
        let lines: Vec<String> = part
            .par_iter()
            .map(|s| {
                let mut out = String::new();
                if let Some(code) = random(*s) {
                    let a = bytes(*s ^ 77, 12);
                    let calls = [("a", a.clone()), ("b", a), ("c", vec![]), ("a", vec![1])];
                    play(&format!("r{s}"), &code, &calls, &mut out);
                    if s % 10 == 0 {
                        let mut bad = code.clone();
                        let at = (*s as usize * 31) % bad.len();
                        bad[at] ^= 1 << (s / 10 % 8);
                        play(&format!("x{s}"), &bad, &calls, &mut out);
                    }
                }
                out
            })
            .collect();
        for l in lines {
            print!("{l}");
        }
    }
}
