use crate::drs::Ov;
use crate::ledger::{LedgerBlock, LedgerTx};
use crate::pool_chain::Payout;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const TX_SALE_CLAIM: &str = "sale_claim";
pub const FLOAT_EGOC: u64 = 4_000_000;
pub const MAX_VOUCHER_BYTES: usize = 10_000;

const USED_PREFIX: &[u8] = b"n2sale:v:";
const VOUCHER_DOMAIN: &str = "ego/sale-voucher/v1";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Voucher {
    pub id: String,
    pub to: String,
    pub amount: u64,
    pub ed25519_pubkey: String,
    pub dilithium_pubkey: String,
    pub ed25519_signature: String,
    pub dilithium_signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub tx: String,
    pub to: String,
    pub amount: u64,
    pub height: u64,
}

pub fn sale_addr() -> &'static str {
    crate::pool_chain::genesis_keys().sale_key.as_str()
}

pub fn active() -> bool {
    crate::net::is_mainnet() && !sale_addr().is_empty()
}

pub fn float_for(sale_key: &str) -> u64 {
    if sale_key.is_empty() {
        0
    } else {
        FLOAT_EGOC * crate::tokenomics::UEGOC_PER_EGOC
    }
}

pub fn is_sale_claim(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_SALE_CLAIM
}

pub fn voucher_message(chain_id: u8, sale: &str, id: &str, to: &str, amount: u64) -> Vec<u8> {
    format!("{VOUCHER_DOMAIN}\n{chain_id}\n{sale}\n{id}\n{to}\n{amount}").into_bytes()
}

fn is_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn voucher_ok(v: &Voucher, sale: &str, chain_id: u8) -> Result<(), String> {
    if !is_id(&v.id) {
        return Err("the voucher id is not 64 lowercase hex characters".into());
    }
    if v.amount == 0 {
        return Err("the voucher pays nothing".into());
    }
    let ed: [u8; 32] = hex::decode(&v.ed25519_pubkey)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("the voucher's Ed25519 key is not 32 bytes")?;
    let dil = hex::decode(&v.dilithium_pubkey).map_err(|_| "the voucher's Dilithium key is not hex")?;
    if !crate::net::key_owns_with(sale, &ed, Some(&ego_core::pq_key_hash(&dil)), chain_id as u32) {
        return Err("the voucher is not signed by the sale wallet".into());
    }
    let msg = voucher_message(chain_id, sale, &v.id, &v.to, v.amount);
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&ed).map_err(|_| "the voucher's Ed25519 key is invalid")?;
    let sig_bytes = hex::decode(&v.ed25519_signature).map_err(|_| "the voucher's Ed25519 signature is not hex")?;
    let sig = ed25519_dalek::Signature::from_slice(&sig_bytes).map_err(|_| "the voucher's Ed25519 signature is malformed")?;
    vk.verify_strict(&msg, &sig).map_err(|_| "the voucher's Ed25519 signature does not verify")?;
    let dil_sig = hex::decode(&v.dilithium_signature).map_err(|_| "the voucher's Dilithium signature is not hex")?;
    if !ego_core::dilithium_verify(&dil, &msg, &dil_sig).unwrap_or(false) {
        return Err("the voucher's Dilithium signature does not verify".into());
    }
    Ok(())
}

pub fn well_formed(tx: &LedgerTx, sale: &str) -> Result<Voucher, String> {
    if !is_sale_claim(tx) {
        return Err(format!("{} is not a sale claim", tx.tx_type));
    }
    if sale.is_empty() {
        return Err("this chain has no sale wallet".into());
    }
    if tx.to != sale || tx.amount != 0 || tx.fee_uegoc != 0 {
        return Err("a sale claim is a zero-amount, zero-fee transaction to the sale wallet".into());
    }
    if tx.call_args.len() > MAX_VOUCHER_BYTES {
        return Err("the sale voucher is too large".into());
    }
    serde_json::from_str::<Voucher>(&tx.call_args).map_err(|e| format!("the sale voucher cannot be read: {e}"))
}

fn used_key(id: &str) -> Vec<u8> {
    [USED_PREFIX, id.as_bytes()].concat()
}

pub fn used(ov: &Ov, id: &str) -> Option<Used> {
    ov.get(&used_key(id)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn check(ov: &Ov, sale: &str, chain_id: u8, tx: &LedgerTx) -> Result<Voucher, String> {
    let v = well_formed(tx, sale)?;
    if v.to != tx.from {
        return Err("the voucher pays another wallet".into());
    }
    voucher_ok(&v, sale, chain_id)?;
    if let Some(u) = used(ov, &v.id).filter(|u| u.tx != tx.hash) {
        return Err(format!("the voucher was already used in {}", u.tx));
    }
    Ok(v)
}

pub fn admit(tx: &LedgerTx) -> Result<(), String> {
    if !is_sale_claim(tx) {
        return Ok(());
    }
    if !active() {
        return Err("sale claims exist only on a mainnet with a sale wallet".into());
    }
    let ov = Ov::new(crate::chain_db::global_db());
    check(&ov, sale_addr(), crate::net::CHAIN_ID, tx).map(|_| ())
}

pub fn validate_with(ov: &Ov, sale: &str, chain_id: u8, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let mut ids = HashSet::new();
    for tx in txs.iter().filter(|t| is_sale_claim(t)) {
        let v = check(ov, sale, chain_id, tx).map_err(|e| format!("sale claim {} refused: {e}", tx.hash))?;
        if !ids.insert(v.id.clone()) {
            return Err(format!("block {} uses sale voucher {} twice", block.height, v.id));
        }
    }
    Ok(())
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    if !active() {
        if let Some(tx) = txs.iter().find(|t| is_sale_claim(t)) {
            return Err(format!("sale claim {} refused: this chain has no sale wallet", tx.hash));
        }
        return Ok(());
    }
    validate_with(ov, sale_addr(), crate::net::CHAIN_ID, block, txs)
}

pub struct Planner {
    ids: HashSet<String>,
    spent: u64,
}

impl Planner {
    pub fn new() -> Self {
        Self { ids: HashSet::new(), spent: 0 }
    }

    pub fn take(&mut self, ov: &Ov, tx: &LedgerTx, balance: &dyn Fn(&str) -> u64) -> bool {
        if !is_sale_claim(tx) {
            return true;
        }
        active() && self.take_with(ov, sale_addr(), crate::net::CHAIN_ID, tx, balance)
    }

    pub fn take_with(&mut self, ov: &Ov, sale: &str, chain_id: u8, tx: &LedgerTx, balance: &dyn Fn(&str) -> u64) -> bool {
        let Ok(v) = check(ov, sale, chain_id, tx) else { return false };
        if used(ov, &v.id).is_some() || self.ids.contains(&v.id) {
            return false;
        }
        if self.spent.saturating_add(v.amount) > balance(sale) {
            return false;
        }
        self.spent += v.amount;
        self.ids.insert(v.id)
    }
}

pub fn settle_with(ov: &mut Ov, sale: &str, chain_id: u8, block: &LedgerBlock, txs: &[&LedgerTx], balance: &dyn Fn(&str) -> u64) -> Vec<Payout> {
    let mut out = Vec::new();
    let mut left = balance(sale);
    for tx in txs.iter().filter(|t| is_sale_claim(t)) {
        let Ok(v) = check(ov, sale, chain_id, tx) else { continue };
        if used(ov, &v.id).is_some() {
            continue;
        }
        if v.amount > left {
            tracing::info!("[Sale] voucher {} waits: the sale wallet holds {left} uEGOC, it pays {}", v.id, v.amount);
            continue;
        }
        left -= v.amount;
        let rec = Used { tx: tx.hash.clone(), to: tx.from.clone(), amount: v.amount, height: block.height };
        ov.put(used_key(&v.id), serde_json::to_vec(&rec).unwrap_or_default());
        tracing::info!("[Sale] voucher {} paid {} uEGOC to {}", v.id, v.amount, tx.from);
        out.push(Payout { from: sale.to_string(), to: tx.from.clone(), amount: v.amount, grant: tx.hash.clone() });
    }
    out
}

pub fn settle(ov: &mut Ov, block: &LedgerBlock, txs: &[&LedgerTx], balance: &dyn Fn(&str) -> u64) -> Vec<Payout> {
    if !active() {
        return Vec::new();
    }
    settle_with(ov, sale_addr(), crate::net::CHAIN_ID, block, txs, balance)
}

pub fn claim_tx(seed: &[u8; 32], from: &str, voucher: &Voucher, nonce: u64, timestamp: i64) -> Option<LedgerTx> {
    use ed25519_dalek::Signer;
    if !active() {
        return None;
    }
    let sk = ed25519_dalek::SigningKey::from_bytes(seed);
    let kp = ego_core::KeyPair::from_bytes(seed).ok()?;
    let mut tx = LedgerTx {
        from: from.to_string(),
        to: sale_addr().to_string(),
        amount: 0,
        fee_uegoc: 0,
        timestamp,
        status: "Pending".into(),
        nonce,
        public_key_ed25519: hex::encode(sk.verifying_key().as_bytes()),
        tx_type: TX_SALE_CLAIM.into(),
        tx_version: crate::ledger::signing_tx_version(),
        chain_id: crate::net::CHAIN_ID,
        call_args: serde_json::to_string(voucher).ok()?,
        ..LedgerTx::default()
    };
    let sign_bytes = crate::ledger::tx_signing_bytes_for(&tx);
    tx.signature = hex::encode(sk.sign(&sign_bytes).to_bytes());
    tx.dilithium_pubkey = hex::encode(&kp.dilithium_public_key().key_data);
    tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&sign_bytes).signature_data);
    tx.hash = format!("0x{}", ego_core::hash_data(&sign_bytes).to_hex());
    Some(tx)
}

#[cfg(test)]
pub fn sign_voucher(seed: &[u8; 32], sale: &str, chain_id: u8, id: &str, to: &str, amount: u64) -> Voucher {
    use ed25519_dalek::Signer;
    let sk = ed25519_dalek::SigningKey::from_bytes(seed);
    let kp = ego_core::KeyPair::from_bytes(seed).unwrap();
    let msg = voucher_message(chain_id, sale, id, to, amount);
    Voucher {
        id: id.to_string(),
        to: to.to_string(),
        amount,
        ed25519_pubkey: hex::encode(sk.verifying_key().as_bytes()),
        dilithium_pubkey: hex::encode(&kp.dilithium_public_key().key_data),
        ed25519_signature: hex::encode(sk.sign(&msg).to_bytes()),
        dilithium_signature: hex::encode(&kp.sign_dilithium(&msg).signature_data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EGOC: u64 = 1_000_000;
    const CHAIN: u8 = 0;

    fn wallet(seed: [u8; 32]) -> String {
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        kp.derive_bech32_address(CHAIN as u32, ego_core::AddressType::EOA, "ego").unwrap()
    }

    fn sale_seed() -> [u8; 32] {
        [41u8; 32]
    }

    fn claim(buyer_seed: [u8; 32], v: &Voucher, sale: &str, n: u64) -> LedgerTx {
        use ed25519_dalek::Signer;
        let sk = ed25519_dalek::SigningKey::from_bytes(&buyer_seed);
        let mut tx = LedgerTx {
            from: wallet(buyer_seed),
            to: sale.to_string(),
            tx_type: TX_SALE_CLAIM.into(),
            nonce: n,
            timestamp: 1_800_000_000 + n as i64,
            public_key_ed25519: hex::encode(sk.verifying_key().as_bytes()),
            call_args: serde_json::to_string(v).unwrap(),
            ..LedgerTx::default()
        };
        tx.hash = format!("0xclaim{n}{}", v.id.get(..8).unwrap_or(&v.id));
        tx
    }

    fn block(h: u64) -> LedgerBlock {
        LedgerBlock { height: h, timestamp: 1_800_000_000 + h as i64, ..LedgerBlock::default() }
    }

    fn id(n: u8) -> String {
        hex::encode([n; 32])
    }

    #[test]
    fn a_voucher_from_the_sale_wallet_pays_its_buyer_once() {
        if !crate::net::is_mainnet() {
            return;
        }
        let sale = wallet(sale_seed());
        let buyer = [7u8; 32];
        let v = sign_voucher(&sale_seed(), &sale, CHAIN, &id(1), &wallet(buyer), 125_000 * EGOC);
        let tx = claim(buyer, &v, &sale, 1);
        let mut ov = Ov::memory();
        validate_with(&ov, &sale, CHAIN, &block(10), std::slice::from_ref(&tx)).unwrap();
        let held = |_: &str| 4_000_000 * EGOC;
        let paid = settle_with(&mut ov, &sale, CHAIN, &block(10), &[&tx], &held);
        assert_eq!(paid.len(), 1);
        assert_eq!((paid[0].from.as_str(), paid[0].to.as_str(), paid[0].amount), (sale.as_str(), wallet(buyer).as_str(), 125_000 * EGOC));
        assert_eq!(used(&ov, &v.id).unwrap().tx, tx.hash);
        assert!(validate_with(&ov, &sale, CHAIN, &block(10), std::slice::from_ref(&tx)).is_ok(), "the same block replays");
        let again = claim(buyer, &v, &sale, 2);
        assert!(check(&ov, &sale, CHAIN, &again).unwrap_err().contains("already used"));
        assert!(settle_with(&mut ov, &sale, CHAIN, &block(11), &[&again], &held).is_empty());
    }

    #[test]
    fn forged_or_misdirected_vouchers_are_refused() {
        if !crate::net::is_mainnet() {
            return;
        }
        let sale = wallet(sale_seed());
        let buyer = [7u8; 32];
        let thief = [8u8; 32];
        let ov = Ov::memory();
        let v = sign_voucher(&sale_seed(), &sale, CHAIN, &id(2), &wallet(buyer), 10 * EGOC);
        assert!(check(&ov, &sale, CHAIN, &claim(thief, &v, &sale, 1)).unwrap_err().contains("another wallet"));
        let forged = sign_voucher(&thief, &sale, CHAIN, &id(3), &wallet(thief), 10 * EGOC);
        assert!(check(&ov, &sale, CHAIN, &claim(thief, &forged, &sale, 1)).unwrap_err().contains("not signed by the sale wallet"));
        let mut raised = v.clone();
        raised.amount = 1_000_000 * EGOC;
        assert!(check(&ov, &sale, CHAIN, &claim(buyer, &raised, &sale, 1)).unwrap_err().contains("does not verify"));
        let other_chain = sign_voucher(&sale_seed(), &sale, 1, &id(4), &wallet(buyer), 10 * EGOC);
        assert!(check(&ov, &sale, CHAIN, &claim(buyer, &other_chain, &sale, 1)).is_err());
        let mut paid_tx = claim(buyer, &v, &sale, 1);
        paid_tx.amount = 1;
        assert!(check(&ov, &sale, CHAIN, &paid_tx).is_err());
        let mut fee_tx = claim(buyer, &v, &sale, 1);
        fee_tx.to = wallet(thief);
        assert!(check(&ov, &sale, CHAIN, &fee_tx).is_err());
        let mut bad_id = v.clone();
        bad_id.id = "XY".into();
        assert!(check(&ov, &sale, CHAIN, &claim(buyer, &bad_id, &sale, 1)).is_err());
    }

    #[test]
    fn a_voucher_waits_while_the_sale_wallet_is_short_and_a_block_cannot_use_one_twice() {
        if !crate::net::is_mainnet() {
            return;
        }
        let sale = wallet(sale_seed());
        let a = [7u8; 32];
        let b = [9u8; 32];
        let va = sign_voucher(&sale_seed(), &sale, CHAIN, &id(5), &wallet(a), 3 * EGOC);
        let vb = sign_voucher(&sale_seed(), &sale, CHAIN, &id(6), &wallet(b), 3 * EGOC);
        let (ta, tb) = (claim(a, &va, &sale, 1), claim(b, &vb, &sale, 1));
        let mut ov = Ov::memory();
        let low = |_: &str| 4 * EGOC;
        let mut plan = Planner::new();
        assert!(plan.take_with(&ov, &sale, CHAIN, &ta, &low));
        assert!(!plan.take_with(&ov, &sale, CHAIN, &tb, &low), "only one fits in the sale wallet");
        assert!(!plan.take_with(&ov, &sale, CHAIN, &claim(a, &va, &sale, 2), &low), "one voucher once per block");
        let paid = settle_with(&mut ov, &sale, CHAIN, &block(20), &[&ta, &tb], &low);
        assert_eq!(paid.len(), 1);
        assert!(used(&ov, &vb.id).is_none(), "the unpaid voucher stays usable");
        let paid = settle_with(&mut ov, &sale, CHAIN, &block(21), &[&tb], &|_: &str| 10 * EGOC);
        assert_eq!(paid.len(), 1);
        let twice = [ta.clone(), claim(a, &va, &sale, 3)];
        let fresh = Ov::memory();
        assert!(validate_with(&fresh, &sale, CHAIN, &block(22), &twice).unwrap_err().contains("twice"));
    }

    const SERVER_VOUCHER: &str = r#"{"id":"0101010101010101010101010101010101010101010101010101010101010101","to":"ego1yrvppacwt50e3qt5gk8zn0sv8a8da6nywcranz6y","amount":125000000000,"ed25519_pubkey":"fa4834147f6e690c3693eff61336046403cd8ae2a14f31b3c407358569239565","dilithium_pubkey":"0d851eb5203868d68ca8e48d70fd7c8edbc1935430ae0757284f750210335510e340b7e9206611d2346ade46b25b0240aa23ec150d6c0581a015262c2b1e09fef8eb43cd830df2d9509e4d82cc29b6af3c5c089afd13e28cf6b73c9b35da458162118866be596b7aef600e652b8f3c7b3e4ef716498a53810b0ea0923bd6b7db2e684d51910e17fd44a24940c19e0fda9d1612a45dd006c993be15701113347854707d0dc598a68a71c3f7ce445fc5cc5f64db0c9df4334bd8cbb631fdcd2043c6f0205dbcb9efb50d5aed5223139da5b7914108b70fe1284dedd84848fbf28c59bf2f2b2493835863ffed92ad6e8a524c483fef20ec8b016882260ceef203ca361c8cebaadbebcbf73a72ad6fea9202e374494cb50f60bed08ea7048a9133a9ff033ac4bcf10a4b2976c0783de69f015ced898b6ca2aaeb2eae1d7fe69d4b29dac4e9c848c4c1eda83bdc9d0b8338b308bb1e2a858ec6445e390444c15341c7c8fb9832539d5121772ed51488e0c576167b13a63f7dd570279d3dfef5558f962dd4e83b14652f8876f9edccf3d85c17a37d8e91df39e8d021165e09f495e5b78220e5c7edaec7f3b69b24157797ad5a7f66a35f5e069867cb6bcc1251b70ed77f867c4f0fc7e56f20b6f20726746bec6f60b497df111724aef441c2881b7345806e042029c5b846b3c895264f5431722de0a8f8cdf03a6c068197b15be38ff8c7270a77ad6e73302646e6db4d0f96a86513a6821c6b698beb92dd15ee69eb2dfb69f7ee9b01826dcbb7b02a1c01af9b0b5d783b0b37fb36b0bc4a3bb251cd22c0838d178fc1e7a65b34f3e72d9bff10b08e4d2d9e76ebda8d76d1df9e56891aee9c4b1c5df6943d7b2c66873361961fcca3651ee0c88067f7d0ff4ef20cb0a3eda4dcc14213970309be75abbf796bb4e047d05d3827216e5c1fea892ee5bca4289d76bab104d3b84e7c5b824900c11cfdf49d58c070881cdb52f885c225d8d5abab38681a31410c1b03ebad651da8bef36f16b1298eb3d31c3691044046f857445a9234ef3aef47fdd6aedf2bbb4ebc1169843a1c54a34523df6cc981274e1106988b50bcf3f653c90a06800f2f8e11af45d131ddae2a6898e447e7aa4e668ed0fb0142321688068f408592e69a00b2f2aa4e5e16669fd27c5c97edbf11701bc77d2f2ac7856243ac487891f9351f2ef53af7d5def0cc80aa736ab9ddd4291ff4383c36817c89209732a1406a718fcd0e0af93d97e208832349b32126a91a7863f7487350bc898ecb29f5d8a97441162dfe6b9e5d1c77feba323f3d05279968f067e4e86cfb4ff3f933e8556a8a384ab987c8accedd5d0ccfc46cac3905a11b100141d995401dbd2266ca0cc287b17a27e1554ef2cb1b12d20c8230bcc496554ad279ff757b2baeddceded34bcbd62338a1dcbe721e1b5df87dcde44ef9541eccc8f20ec01d2aabeaa59ca5a3101dab86a8e3dd6c766f7efe72c755ce961b97e1600c03b03f1623b27adff5b866e2bdcf1671def9c1d087b49c2cb948f17dedd1f7ad85e7846cb65007a7ec7021f5597ed23c7ed8b0e8cdcda020d4fc3a50afea5effe7bb7268fbed751d228ec532a4ffe5cde91e19b3caef9f25c7046df5e760de3bc91d7650dec9c3cc33d85e8f1f44c120b90fdfbdd7050a7463378f23178699d9f1d5233f81c01420b03c9be51e5a2c1c970788db65b72dc7e3f8fdea3e84b4019af35d2b10816a9b42ce0cc6bafa935eb32fa63840dee2a6ad61746727416238f7787d114e6920d5b4bc4d996c126a6bb9dae9224aa1b658ce5b1ce1009d0b4817a1c6cb89201f3acade89eec2212fdddf886d97e5a8fbed4d5c9e0ef9","ed25519_signature":"8800357af81e678e9a16acb96c1604565ee4e172908985b3fed62e3e5fbea194a31b1c117582225c2bae07cdc8204c6a5c02afaf22c7ef9e663a81773e756808","dilithium_signature":"dc98f39b2ae3aa5abea51ff805da201325df6eb6c62bd9931ee2dbffbb3b7ce096574277dea68d44b8f75bad925a83b8e6f08f130caab70589b8b043ddbf964be5eb052af575b2f12011744fad1ad4dd595eafd17e879b4e79e565e66575bdfad510a9fa194cc7fcaa395e4f6be6ab75c1b5604aeb5c693ff909f968e7f93034f8a104f411e5d723992d742f4612982c8a06e5420f1447172390c7bd3d9e6c67c184f5225d8d5bbb43929c672bbb31f70d55a9ee7fb18a85ad04eea584ad4a3727edf9c710affe2260061079ac3c1b197265b022d2ff09f9d2dd2fa1b50e9001ca8c948c02c87ed72f5287c6b3d25ba9f463f2cabcf6d16b0457f785e9bc6d68938aae2b778539cc3b0d388db2212c6ba02be3bd6ba402ed90834151a6ecf6c50e5f1d4184e8fb2f9800a4e51afa42a7f844490f422bce2b882ac38293b6aefb39cf770b1b17d4fd7336467309b1888b1cb64fe28f7dac1dcd74c7f3fa3a196192abf3d1ccd7f4551dbc368910b97d2d0d49f2882db1802e6303b6e99152e93f7da186aebd0a04976dc05d6de5d6296d15e1b776d3003db91ff1a1516fc1a93a8de98187e14f03d79079e1d2b1f93e4f818042501f9e61e422ec0e2b9892d9b8fd4d9620f332be0a9f004d7525f702dcde2001bbe55cc5f9e2423d09e8e88abb1e0f5e1fd5d17bce0427e977a5b6ff4c074789f96e6c723e9dff0b4c61641a8e0e73e9673953ce280d52efd293d1c503ca8a8a6f05ce085d0c4d9bc281f1f0b88a8b2c1352b7539c8270c959ed7c3992fd99f199464b53705f4c3b603f602c37830edac9d5cf90fd40556adeef56375508272f4088d1fbd6fc6680a824c64f3a18e94d6dc7e88dc6d554fc9929bffb7daaa36b58e78c8ba31ce020c4d2adb55fd7c45675311210fd77ff53108bb28d61d6685fa95c53d53f30f0a23ade34928a0766df8d2a917d5f336ba23a31d2a9d243af0aa38ba94119b9065a5cdf7a49a9ec079fdcd9f30a06e211cf055fd63ac2f3efd3e47c815726d92b4dd2f33070a745ccea95c61fc03512b5c59004e571018e7e93e20c029af0ba5f100155cf1a4e088a12e691fdc014c5bffb7b3385f78ef22f2676ceefd3d8f383cb7f2f877cfd6f4839c9d4892d985642fdd4fd7d127964346e3345cebe52d0b061a8d7c00b90581681978969bc281cc476f3ed8f540803d28065121861c40a0e0c603bb45bd244c943c65bb174ec9e8e76eca0c3c032d4b23faf60f194541eec8256d6fe51d09a1d59790864a9564cf10e0383ccf4db0fb43bbfe325a1b8eeddb6154482a0490a47a7587ddc18c88d7714db2a153c6dbf81c05ec073efe7cfb998e7c7047fb6a2134dc0d157d30a45aa5e12b814b763915328839562be60ee2318adc0e0176b5f1f0630f18f5a9fbe24aae8609c53484e1952e731cbd90cc6ae0e2a44d64d5b14a6af28e90f48859c7d6788ec3e3951d662811d591249e1dcdb34e2c31f6abdf5223096918e16516634870e432988bb5a4b1658566ccccf1cbd55f0589b00e3ee1f187fd053bb181a72ed064837d922883c3e83fe682817dd6698d2b5683a4a76b17816128a848cd55e070cdaf433cbb697616a5015b2b1b762f0ebb997bd18ac23e122356d123b12afc0bc8ca0f733d43388990b1036e490fbf04325e00c0521be6a585141c1e80353c8eea90ca116e3d47d65f11dd47a4599d09e3c0a85e5264e5fb0ed20a8fa6ef8aa06e777bd403b52385b11f028fa40d7b7ed70c4f26f2fad1fb7628bba09489d36963e0a52f3ab64cc30fb3fe5ec020f8fe1a763df631b4abd07539a84a37dfa6123799d08ab0d87407d07e702068d47b70e6641dc9475f79a716902539ef899a52f2671496d50d05618dc9bac74bba9671dc98ee18ee2b036b1ff2ab859a2d37f4cc4e2ff8d1f7a5af6577b2c3cc25e0bed6d29e81be7bf06a47e4c4ee06d006af64583ad91d278ed53fc7d94ba55c77ca59a900eeb299d2eebc93802e4773d5d965cb2e0ca48c24d1603b7c1c7edb87885a866615726b8eb7c5f88e9cd8e95b1100c7e89ec1460fd12aac342657cee9287440723dc73f333972310b554cdac9ed284c5d7f016183e5bb2c32d55a38d8e4fe353e5bddedfbcb87da906ebe21a389addc162ed3addd3286bc75eba446cec22658c3a13b8a7455ddba3f90eb52e6f67302bf9c9abc1bd5cbda0882c6c0cb8e22bfb33c3938740d5f4a1443ebdad14cf3afd424dddbabc084bf8131baed82922bc93b6a0a2400ae49481f1ee09743ea9ec665d7871cfe180f9a62b3bca56ae0a35a861e27ee04b56e68c13bffccc5314a67a1ad9126738f63e4554ce30fdf7ebb88339dd96600a4a448a56a585740dbc5263164d1ffd7fe6da28f981a1f9e472d65e07976aa5cdb7d0be1b4bb268c829fb4eb1ad732dc01ae031e89a929f94594c29af2cd2459d64be4f39ebabbcdd2d05fde0d677c1b2ac84f32f19a43d29df03e5dfa9a27ea91510083255c24788d762d4854634b7c93bb5b470d4ff2a6e674334eced4c3c45401eeb6b4a615f73d29d5ec974f604da6c230e8b511a3a1c190c6d7ac03e6c0ca1578d64a06e4f98e059af9d504fade1904e36a2d5e083438970939a5c30d5fcf74071195a2844a63c4c4cfa9a5571cb0ab0c14a78c8ef33f13582ec25b0da03f64171d717a0a53bceab66801e0d0fca37a444e61d32ae9aacd4cd9d7c240d4a37104cfc86d981902f209399f049e14bf53026d8ba0b0bcd27c2f0d76404cc1bb5689e6b9d3160915a5caea57c4dc7800a84ae0ca409b000239fd6eead19fbef0d4510c49ebeb52151aa18e943e04750ea91cecda8bbe617324541121c4575c854049861f1b7aeee012e1b0cbce75a0c5f5618b87c82274b882b55b6f006a466107c6bcf12769a2b5532caedfd24d40c6ea96ed1f20bae4351a1dc554852e9542740540a7bfc2f358061351648e11ff79b2269945b778cfe6d4a4b1dc92bd452c01ac5c3e1a376bf5e5ea7b2b7fe4ecff7ccf3e7b89d0b7f3990530a14bbeac301724e0ae58402d4b8ce8ac4eeed300b086939171756a297d3b366a0c0e5b4d375b78790a408c76fe139020a504077894c05d1cf3881ae8632708d0fc9c016786941c3fd619e7d46edaf91da12a337f984a62362bd25a91c9fe130ed6ddf436a186bef25d57027e267b97ca47201617148529618deadaa93a4ed975ca0a003622a040b7f4c8635f37bd152f35cb32f56e075fb4117d72f7d5d994bb2a1e09b86678596a029dd9b95c2c0bd12421e5c7f80bf682e16ce6817923647695603052b54608f9ab7b9c0c3d9ebf5fa12272b334c576f7986939699a2a4a9b9bfcad0d202333a62687a7c9cacadb0bbc0d3ea0d1a1f4b84959bacc3c8cacccfd5f40000000000000000000000000000000f233241"}"#;

    #[test]
    fn a_voucher_signed_by_the_payment_server_verifies_on_the_chain() {
        if !crate::net::is_mainnet() {
            return;
        }
        let sale = wallet(sale_seed());
        assert_eq!(sale, "ego1yqdd8k2e8u9vvul84wg9ngnwedf2vlsft5qzhp06", "the server derives the same sale wallet address");
        let v: Voucher = serde_json::from_str(SERVER_VOUCHER).unwrap();
        assert_eq!(v.to, wallet([7u8; 32]));
        voucher_ok(&v, &sale, CHAIN).unwrap();
        let ours = sign_voucher(&sale_seed(), &sale, CHAIN, &v.id, &v.to, v.amount);
        assert_eq!((ours.ed25519_pubkey, ours.dilithium_pubkey, ours.ed25519_signature), (v.ed25519_pubkey, v.dilithium_pubkey, v.ed25519_signature));
    }

    #[test]
    fn the_float_comes_out_of_the_ecosystem_pool_only_with_a_sale_wallet() {
        assert_eq!(float_for(""), 0);
        assert_eq!(float_for("ego1anything"), FLOAT_EGOC * EGOC);
    }
}
