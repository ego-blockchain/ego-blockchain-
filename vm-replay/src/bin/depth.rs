use ego_vm::{call_on, ContractSource, ContractState, ExecEnv};

struct One(Vec<u8>);

impl ContractSource for One {
    fn code(&self, _: &str) -> Option<Vec<u8>> {
        Some(self.0.clone())
    }
    fn state(&self, _: &str) -> ContractState {
        ContractState::default()
    }
}

fn passes(src: &One, n: u32) -> bool {
    let env = ExecEnv {
        block_height: 1,
        timestamp: 1,
        fuel: 1_000_000_000,
        allow_transfers: false,
        #[cfg(feature = "strict-field")]
        strict: true,
    };
    call_on(src, "c", "egot1bob", "go", &n.to_le_bytes(), env).unwrap().result.success
}

fn deepest(text: &str) -> u32 {
    let src = One(wat::parse_str(text).unwrap());
    let (mut lo, mut hi) = (0u32, 120_000u32);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if passes(&src, mid) { lo = mid } else { hi = mid }
    }
    lo
}

fn live(k: usize, ty: &str) -> String {
    let load = |i: usize| format!("(local.set $v{i} ({ty}.load (i32.const {})))", i * 16);
    let store = |i: usize| format!("({ty}.store (i32.const {}) (local.get $v{i}))", i * 16);
    let locals: String = (0..k).map(|i| format!("(local $v{i} {ty})")).collect();
    let loads: String = (0..k).map(load).collect();
    let stores: String = (0..k).map(store).collect();
    format!(
        r#"(module (memory (export "memory") 1) (func $f (param i32) {locals} {loads}
        (if (local.get 0) (then (call $f (i32.sub (local.get 0) (i32.const 1))))) {stores})
        (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#
    )
}

fn main() {
    for ty in ["i32", "i64", "f64", "v128"] {
        for k in [0usize, 1, 2, 4, 6, 8, 10, 12, 16, 20, 24, 32] {
            println!("{ty} {k} {}", deepest(&live(k, ty)));
        }
    }
}
