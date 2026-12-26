pub mod abi;
pub mod depth;
pub mod error;
pub mod evm;
pub mod executor;
pub mod host;
pub mod parallel;
pub mod state;
pub mod types;

pub use abi::{AbiDecoder, AbiEncoder, AbiError, AbiType, AbiValue, FunctionSelector};
pub use evm::{EvmCallResult, EvmExecutor};

pub fn evm_with_contracts_dir(dir: &std::path::Path) -> EvmExecutor {
    EvmExecutor::with_state_path(dir.join("evm_state.json"))
}
pub use executor::{
    call_on, contract_address_for, deploy_on, exported_functions, CallEffects, DeployEffects,
    ExecEnv, Executor, TRANSFERS_DISABLED,
};
pub use host::CrossCallRequest;
pub use state::{ContractSource, ContractState};
pub use types::{CallResult, ContractAddress, ContractEvent, ContractManifest, DeployResult};
pub use error::VmError;
pub use parallel::{PendingTx, AccessSet, BatchResult, schedule_batch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_executor_new() {
        let tmp = std::env::temp_dir().join("ego_vm_test");
        let exec = Executor::new(tmp);
        assert!(exec.is_ok());
    }

    #[test]
    fn test_deploy_i64_init_with_empty_args() {
        let src = r#"contract MyToken {
            pub fn init(supply: u64) {
                storage.set("supply", supply);
            }
            pub fn total_supply() -> u64 {
                return storage.get_u64("supply");
            }
        }"#;
        let wasm = urego_compiler::compile(src).expect("template must compile");
        let tmp = std::env::temp_dir().join(format!("ego_vm_test_deploy_{}", std::process::id()));
        let exec = Executor::new(tmp.clone()).unwrap();

        let r = exec.deploy(&wasm, "egot1deployer", &[], 1, 0, types::DEFAULT_DEPLOY_FUEL);
        assert!(r.is_ok(), "deploy with empty init args failed: {:?}", r.err());

        let supply: u64 = 1_000_000;
        let r2 = exec.deploy(&wasm, "egot1deployer2", &supply.to_le_bytes(), 1, 0, types::DEFAULT_DEPLOY_FUEL);
        assert!(r2.is_ok(), "deploy with u64 init arg failed: {:?}", r2.err());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[derive(Default)]
    struct MemSource {
        code:   std::collections::BTreeMap<String, Vec<u8>>,
        states: std::collections::BTreeMap<String, ContractState>,
    }

    impl ContractSource for MemSource {
        fn code(&self, addr: &str) -> Option<Vec<u8>> { self.code.get(addr).cloned() }
        fn state(&self, addr: &str) -> ContractState { self.states.get(addr).cloned().unwrap_or_default() }
    }

    fn env(height: u64, ts: i64, allow_transfers: bool) -> ExecEnv {
        ExecEnv { block_height: height, timestamp: ts, fuel: types::DEFAULT_CALL_FUEL, allow_transfers, strict: false }
    }

    fn strict(height: u64) -> ExecEnv {
        ExecEnv { strict: true, ..env(height, 5, false) }
    }

    fn deployed(wat: &str) -> (MemSource, String) {
        let wasm = wat::parse_str(wat).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], strict(1)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);
        src.states.insert(addr.clone(), fx.state);
        (src, addr)
    }

    #[test]
    fn an_ordinary_contract_gives_the_same_state_under_strict_rules() {
        let (src, addr) = deployed_counter();
        let a = call_on(&src, &addr, "egot1bob", "bump", &[], env(8, 5, false)).unwrap();
        let b = call_on(&src, &addr, "egot1bob", "bump", &[], strict(8)).unwrap();
        assert!(b.result.success, "{:?}", b.result.error);
        assert_eq!(a.states[&addr], b.states[&addr]);
        assert!(b.result.ru_used > a.result.ru_used, "host calls must be charged");
    }

    #[test]
    fn a_flood_of_events_runs_out_of_fuel() {
        let (src, addr) = deployed(r#"(module
            (import "env" "events_emit" (func $e (param i32 i32 i32 i32)))
            (memory (export "memory") 200)
            (func (export "init"))
            (func (export "flood") (loop $l
                (call $e (i32.const 0) (i32.const 4) (i32.const 0) (i32.const 1000000)) (br $l))))"#);
        let started = std::time::Instant::now();
        let r = call_on(&src, &addr, "egot1bob", "flood", &[], strict(2)).unwrap();
        assert_eq!(r.result.error.as_deref(), Some("Fuel exhausted"));
        assert!(r.result.events.is_empty());
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn a_host_call_that_was_not_paid_for_fails_the_whole_call() {
        let (src, addr) = deployed(r#"(module
            (import "env" "storage_set" (func $s (param i32 i32 i32 i32 i32 i32)))
            (import "env" "blake3_hash" (func $h (param i32 i32 i32)))
            (memory (export "memory") 200)
            (func (export "init"))
            (func (export "go")
                (call $s (i32.const 0) (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 0) (i32.const 8))
                (call $h (i32.const 0) (i32.const 13000000) (i32.const 0))))"#);
        let r = call_on(&src, &addr, "egot1bob", "go", &[], strict(2)).unwrap();
        assert!(!r.result.success);
        assert!(r.states.is_empty());
    }

    #[test]
    fn a_contract_cannot_grow_its_storage_without_end() {
        let (mut src, addr) = deployed(r#"(module
            (import "env" "storage_set" (func $s (param i32 i32 i32 i32 i32 i32)))
            (memory (export "memory") 2)
            (func (export "init"))
            (func (export "fill") (param $n i32)
                (i32.store (i32.const 0) (i32.or (local.get $n) (i32.const 0x30303030)))
                (call $s (i32.const 0) (i32.const 1) (i32.const 0) (i32.const 4) (i32.const 64) (i32.const 65536))))"#);
        let mut full = None;
        for n in 0u32..64 {
            let k = (n & 15) | ((n >> 4) << 8);
            let r = call_on(&src, &addr, "egot1bob", "fill", &k.to_le_bytes(), strict(2 + n as u64)).unwrap();
            if !r.result.success {
                full = r.result.error;
                break;
            }
            src.states.extend(r.states);
        }
        assert!(full.unwrap().contains(crate::executor::STORAGE_FULL));
        assert!(src.states[&addr].total_bytes() <= types::MAX_STATE_BYTES);
    }

    #[test]
    fn contracts_calling_each_other_share_one_budget() {
        let (src, addr) = deployed(r#"(module
            (import "env" "sys_contract_addr" (func $me (param i32) (result i32)))
            (import "env" "ego_cross_call" (func $x (param i32 i32 i32 i32 i32 i32 i64) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 100) "fan")
            (func (export "init"))
            (func (export "fan") (local $i i32) (local $n i32)
                (local.set $n (call $me (i32.const 0)))
                (loop $l
                    (drop (call $x (i32.const 0) (local.get $n) (i32.const 100) (i32.const 3) (i32.const 0) (i32.const 0) (i64.const 10000000)))
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br_if $l (i32.lt_s (local.get $i) (i32.const 50))))))"#);
        let started = std::time::Instant::now();
        let r = call_on(&src, &addr, "egot1bob", "fan", &[], strict(2)).unwrap();
        assert!(!r.result.success);
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn a_contract_without_memory_cannot_crash_the_node() {
        for name in ["sys_caller", "sys_contract_addr"] {
            let (src, addr) = deployed(&format!(r#"(module
                (import "env" "{name}" (func $c (param i32) (result i32)))
                (func (export "init"))
                (func (export "go") (drop (call $c (i32.const 0)))))"#));
            for e in [strict(2), env(2, 2, false)] {
                call_on(&src, &addr, "egot1bob", "go", &[], e).unwrap();
            }
        }
    }

    #[test]
    fn endless_recursion_leaves_one_short_reason() {
        let (src, addr) = deployed(r#"(module (func $f (call $f) (call $f)) (func (export "init")) (func (export "go") (call $f)))"#);
        let r = call_on(&src, &addr, "egot1bob", "go", &[], strict(2)).unwrap();
        assert_eq!(r.result.error.as_deref(), Some("Execution error: this contract's calls are nested too deep"));
    }

    fn deepest(text: &str) -> u32 {
        let (src, addr) = deployed(text);
        let (mut lo, mut hi) = (0u32, 100_000u32);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            let e = ExecEnv { fuel: 1_000_000_000, ..strict(2) };
            let r = call_on(&src, &addr, "egot1bob", "go", &mid.to_le_bytes(), e).unwrap();
            if r.result.success {
                lo = mid;
            } else {
                assert_eq!(r.result.error.as_deref(), Some("Execution error: this contract's calls are nested too deep"));
                hi = mid;
            }
        }
        lo
    }

    #[test]
    fn the_call_depth_is_the_same_on_every_computer() {
        let small = r#"(module (func $f (param i32) (if (local.get 0) (then (call $f (i32.sub (local.get 0) (i32.const 1))))))
            (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#;
        assert_eq!(deepest(small), 34_951);
        let through_table = r#"(module (type $t (func (param i32))) (table funcref (elem $f)) (global $g (mut i32) (i32.const 0))
            (func $f (param i32) (if (local.get 0) (then (call_indirect (type $t) (i32.sub (local.get 0) (i32.const 1)) (i32.const 0)))))
            (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#;
        assert_eq!(deepest(through_table), 33_824);
        for k in [40usize, 400, 4000] {
            let each = |f: &dyn Fn(usize) -> String| (0..k).map(f).collect::<String>();
            let wide = format!(r#"(module (memory (export "memory") 2) (func $f (param i32) {} {}
                (if (local.get 0) (then (call $f (i32.sub (local.get 0) (i32.const 1))))) {})
                (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#,
                each(&|i| format!("(local $v{i} v128)")),
                each(&|i| format!("(local.set $v{i} (v128.load (i32.const {})))", i * 16)),
                each(&|i| format!("(v128.store (i32.const {}) (local.get $v{i}))", i * 16)));
            assert!(deepest(&wide) > 10);
            let hoisted = format!(r#"(module (memory (export "memory") 2) (func $f (param i32) (loop $l {}
                (if (local.get 0) (then (call $f (i32.sub (local.get 0) (i32.const 1))))) {} (br_if $l (i32.load (i32.const 0)))))
                (func (export "init")) (func (export "go") (param i32) (call $f (local.get 0))))"#,
                each(&|i| format!("(i64.store (i32.const 64) (i64.mul (i64.extend_i32_u (local.get 0)) (i64.const {})))", i * 7 + 3)),
                each(&|i| format!("(i64.store (i32.const 64) (i64.mul (i64.extend_i32_u (local.get 0)) (i64.const {})))", i * 7 + 3)));
            assert!(deepest(&hoisted) > 5);
        }
    }

    #[test]
    fn a_contract_that_catches_no_depth_limit_still_counts_back_down() {
        let (src, addr) = deployed(r#"(module (func $leaf) (func (export "init"))
            (func (export "go") (param i32) (loop $l (call $leaf) (local.set 0 (i32.sub (local.get 0) (i32.const 1))) (br_if $l (local.get 0)))))"#);
        let r = call_on(&src, &addr, "egot1bob", "go", &200_000u32.to_le_bytes(), strict(2)).unwrap();
        assert!(r.result.success, "{:?}", r.result.error);
    }

    #[test]
    fn a_contract_with_shared_memory_does_not_run() {
        let wasm = wat::parse_str(r#"(module (memory 1 2 shared) (func (export "init")))"#).unwrap();
        let old = deploy_on(&MemSource::default(), &wasm, "egot1alice", &[], env(1, 1, false)).unwrap_err().to_string();
        assert!(old.contains("shared memory support is disabled"), "{old}");
        assert!(deploy_on(&MemSource::default(), &wasm, "egot1alice", &[], strict(1)).is_err());
    }

    #[test]
    fn text_is_not_taken_as_contract_code() {
        assert!(deploy_on(&MemSource::default(), b"(module (func (export \"init\")))", "egot1alice", &[], strict(1)).is_err());
    }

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

    fn deployed_counter() -> (MemSource, String) {
        let wasm = urego_compiler::compile(COUNTER).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(7, 1_700_000_000, false)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);
        src.states.insert(addr.clone(), fx.state);
        (src, addr)
    }

    #[test]
    fn working_against_a_source_writes_nothing_until_the_caller_commits() {
        let (src, addr) = deployed_counter();
        let before = src.state(&addr);
        let fx = call_on(&src, &addr, "egot1bob", "bump", &[], env(8, 1_700_000_010, false)).unwrap();
        assert!(fx.result.success, "{:?}", fx.result.error);
        assert_eq!(src.state(&addr), before, "a call must only describe its effects");
        assert_eq!(fx.states[&addr].get("", "count"), Some(1u64.to_le_bytes().to_vec()));
    }

    #[test]
    fn the_same_inputs_give_the_same_effects() {
        let (a, addr) = deployed_counter();
        let (b, addr_b) = deployed_counter();
        assert_eq!(addr, addr_b);
        let fa = call_on(&a, &addr, "egot1bob", "bump", &[], env(8, 5, false)).unwrap();
        let fb = call_on(&b, &addr, "egot1bob", "bump", &[], env(8, 5, false)).unwrap();
        assert_eq!(serde_json::to_string(&fa.states).unwrap(), serde_json::to_string(&fb.states).unwrap());
        assert_eq!(fa.result.ru_used, fb.result.ru_used);
    }

    #[test]
    fn deploy_records_the_block_time_not_the_clock() {
        let wasm = urego_compiler::compile(COUNTER).unwrap();
        let fx = deploy_on(&MemSource::default(), &wasm, "egot1alice", &[], env(7, 1_234, false)).unwrap();
        assert_eq!(fx.manifest.unwrap().deployed_at, 1_234);
    }

    #[test]
    fn a_view_returns_its_value() {
        let (mut src, addr) = deployed_counter();
        let fx = call_on(&src, &addr, "egot1bob", "bump", &[], env(8, 5, false)).unwrap();
        src.states.extend(fx.states);
        let view = call_on(&src, &addr, "egot1bob", "count", &[], env(9, 6, false)).unwrap();
        assert_eq!(view.result.return_val, 1i64.to_le_bytes().to_vec());
    }

    #[test]
    fn moving_egoc_is_refused_when_transfers_are_off() {
        let wat = r#"(module
            (import "env" "egoc_transfer" (func $t (param i32 i32 i64)))
            (memory (export "memory") 1)
            (data (i32.const 0) "egot1thief")
            (func (export "init"))
            (func (export "drain") (call $t (i32.const 0) (i32.const 10) (i64.const 5))))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(1, 1, false)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);

        let off = call_on(&src, &addr, "egot1bob", "drain", &[], env(2, 2, false)).unwrap();
        assert!(!off.result.success);
        assert_eq!(off.result.error.as_deref(), Some(TRANSFERS_DISABLED));
        assert!(off.states.is_empty(), "a refused call must change nothing");

        let on = call_on(&src, &addr, "egot1bob", "drain", &[], env(2, 2, true)).unwrap();
        assert!(on.result.success);
        assert_eq!(on.result.transfers, vec![("egot1thief".to_string(), 5)]);
    }

    #[test]
    fn redeploying_the_same_code_is_a_no_op() {
        let (src, addr) = deployed_counter();
        let wasm = urego_compiler::compile(COUNTER).unwrap();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(9, 9, false)).unwrap();
        assert!(fx.existed);
        assert_eq!(fx.result.contract_address, addr);
    }

    #[test]
    fn reading_a_key_never_written_gives_zero() {
        let src_code = r#"contract Stale {
            pub fn init() {
                storage.set("a", 5);
            }
            pub fn missing_after_a() -> u64 {
                let a: u64 = storage.get_u64("a");
                return storage.get_u64("never_set");
            }
        }"#;
        let wasm = urego_compiler::compile(src_code).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(1, 1, false)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);
        src.states.insert(addr.clone(), fx.state);
        let view = call_on(&src, &addr, "egot1bob", "missing_after_a", &[], env(2, 2, false)).unwrap();
        assert_eq!(view.result.return_val, 0i64.to_le_bytes().to_vec(),
            "a missing key must read as 0, not whatever the previous read left behind");
    }

    #[test]
    fn a_failing_assert_fails_the_call_instead_of_the_process() {
        let src_code = r#"contract Picky {
            pub fn init() {
                storage.set("a", 1);
            }
            pub fn refuse() {
                assert(1 == 2, "never");
            }
        }"#;
        let wasm = urego_compiler::compile(src_code).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(1, 1, false)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);
        let call = call_on(&src, &addr, "egot1bob", "refuse", &[], env(2, 2, false)).unwrap();
        assert!(!call.result.success);
        assert!(call.states.is_empty());
    }

    #[test]
    fn running_out_of_fuel_fails_the_call_instead_of_the_process() {
        let wat = r#"(module
            (memory (export "memory") 1)
            (func (export "init"))
            (func (export "spin") (loop $l (br $l))))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let mut src = MemSource::default();
        let fx = deploy_on(&src, &wasm, "egot1alice", &[], env(1, 1, false)).unwrap();
        let addr = fx.result.contract_address.clone();
        src.code.insert(addr.clone(), fx.code);
        let call = call_on(&src, &addr, "egot1bob", "spin", &[], env(2, 2, false)).unwrap();
        assert!(!call.result.success);
        assert_eq!(call.result.error.as_deref(), Some("Fuel exhausted"));
    }

    #[test]
    fn exports_describe_the_callable_functions() {
        let wasm = urego_compiler::compile(COUNTER).unwrap();
        let abi = exported_functions(&wasm).unwrap();
        assert!(abi.contains(&"bump()".to_string()), "{abi:?}");
        assert!(abi.contains(&"count() \u{2192} u64".to_string()), "{abi:?}");
    }
}
