use wasmtime::{StoreLimits, StoreLimitsBuilder};
use crate::state::ContractState;
use crate::types::{ContractEvent, MAX_MEMORY_PAGES, MAX_TABLE_ELEMENTS};

#[derive(Debug, Clone)]
pub struct CrossCallRequest {
    pub contract_addr: String,
    pub entrypoint: String,
    pub args: Vec<u8>,
    pub fuel: u64,
}

pub struct HostCtx {

    pub contract_addr: String,

    pub caller: String,

    pub block_height: u64,

    pub timestamp: i64,

    pub state: ContractState,

    pub events: Vec<ContractEvent>,

    pub transfers: Vec<(String, u64)>,

    pub host_ru: u64,

    pub limiter: StoreLimits,

    pub call_depth: u32,

    pub pending_cross_calls: Vec<CrossCallRequest>,

    pub metered: bool,

    pub halted: Option<&'static str>,

    pub state_bytes: usize,
}

pub const MAX_TABLES: u32 = 10;

fn limits() -> StoreLimitsBuilder {
    StoreLimitsBuilder::new()
        .memory_size(MAX_MEMORY_PAGES as usize * 65536)
        .instances(1)
        .tables(MAX_TABLES as usize)
        .memories(1)
}

impl HostCtx {
    pub fn new(
        contract_addr: String,
        caller: String,
        block_height: u64,
        timestamp: i64,
        state: ContractState,
    ) -> Self {
        Self {
            contract_addr,
            caller,
            block_height,
            timestamp,
            state,
            events: Vec::new(),
            transfers: Vec::new(),
            host_ru: 0,
            limiter: limits().build(),
            call_depth: 0,
            pending_cross_calls: Vec::new(),
            metered: false,
            halted: None,
            state_bytes: 0,
        }
    }

    pub fn metered(mut self, on: bool) -> Self {
        self.metered = on;
        if on {
            self.state_bytes = self.state.total_bytes();
            self.limiter = limits().table_elements(MAX_TABLE_ELEMENTS).build();
        }
        self
    }
}

pub mod ru_cost {
    pub const STORAGE_GET:      u64 = 100;
    pub const STORAGE_SET:      u64 = 500;
    pub const STORAGE_DEL:      u64 = 200;
    pub const EVENTS_EMIT:      u64 = 300;
    pub const BLAKE2S:          u64 = 200;
    pub const BLAKE3:           u64 = 200;
    pub const EGOC_BALANCE:     u64 = 50;
    pub const EGOC_TRANSFER:    u64 = 1_000;
    pub const SYSVAR:           u64 = 10;

    pub const EGO20_EMIT_EVENT: u64 = 400;
    pub const CROSS_CALL:       u64 = 5_000;
}
