use crate::drs::{bit, decode_members, epoch_of, epoch_start, load_rec, load_rota, set_bit, tm_ready_set, Ov, ReadyBatch, MIN_COMMITTEE};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Switch {
    pub id: u32,
    pub earliest: u64,
}

pub const HOSTING_SWITCH: u32 = 1;
pub const GAME_SWITCH: u32 = 2;

pub const SWITCHES: &[Switch] = &[Switch { id: HOSTING_SWITCH, earliest: u64::MAX }, Switch { id: GAME_SWITCH, earliest: u64::MAX }];

pub const PASS_EPOCHS: u64 = 4;
pub const LEAD_EPOCHS: u64 = 2;
pub const FILTER_EPOCHS: u64 = 500;
pub const KEEP_EPOCHS: u64 = 32;
pub const MAX_SIGNALS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SwitchSignal {
    pub switch: u32,
    pub sig: String,
    pub members: String,
}

pub fn lenient<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(items) => items.into_iter().filter_map(|i| serde_json::from_value(i).ok()).collect(),
        _ => Vec::new(),
    })
}

pub fn signal_message(id: u32, epoch: u64, seed: &str) -> Vec<u8> {
    format!("ego/switch/v1/{id}:{epoch}:{seed}").into_bytes()
}

fn on_key(id: u32) -> Vec<u8> {
    format!("n2rule:on:{id:010}").into_bytes()
}

fn run_key(id: u32) -> Vec<u8> {
    format!("n2rule:run:{id:010}").into_bytes()
}

fn sig_key(id: u32, epoch: u64) -> Vec<u8> {
    format!("n2rule:sig:{id:010}:{epoch:020}").into_bytes()
}

fn u64_of(v: &[u8]) -> Option<u64> {
    v.get(..8)?.try_into().ok().map(u64::from_le_bytes)
}

fn count(bits: &[u8]) -> usize {
    bits.iter().map(|b| b.count_ones() as usize).sum()
}

pub fn active_from(ov: &Ov, id: u32) -> Option<u64> {
    ov.get(&on_key(id)).and_then(|v| u64_of(&v))
}

pub fn active_at(ov: &Ov, id: u32, height: u64) -> bool {
    active_from(ov, id).map_or(false, |h| height >= h)
}

pub fn signal_bits(ov: &Ov, id: u32, epoch: u64) -> Vec<u8> {
    ov.get(&sig_key(id, epoch)).unwrap_or_default()
}

fn filtering(ov: &Ov, id: u32, epoch: u64) -> bool {
    active_from(ov, id).map_or(false, |h| {
        let first = epoch_of(h);
        epoch >= first && epoch < first.saturating_add(FILTER_EPOCHS)
    })
}

pub fn signalling(ov: &Ov, epoch: u64) -> Vec<u32> {
    signalling_in(ov, epoch, SWITCHES)
}

fn signalling_in(ov: &Ov, epoch: u64, switches: &[Switch]) -> Vec<u32> {
    let first = epoch_start(epoch);
    switches
        .iter()
        .filter(|s| s.earliest <= first)
        .filter(|s| active_from(ov, s.id).map_or(true, |h| epoch < epoch_of(h).saturating_add(FILTER_EPOCHS)))
        .map(|s| s.id)
        .collect()
}

pub fn eligible(ov: &Ov, epoch: u64, bits: Vec<u8>) -> Vec<u8> {
    eligible_in(ov, epoch, bits, SWITCHES)
}

fn eligible_in(ov: &Ov, epoch: u64, bits: Vec<u8>, switches: &[Switch]) -> Vec<u8> {
    let mut kept = bits.clone();
    for s in switches.iter().filter(|s| filtering(ov, s.id, epoch)) {
        let signalled = signal_bits(ov, s.id, epoch);
        for (i, b) in kept.iter_mut().enumerate() {
            *b &= signalled.get(i).copied().unwrap_or(0);
        }
    }
    if count(&kept) >= MIN_COMMITTEE { kept } else { bits }
}

pub fn owes_signal(ov: &Ov, epoch: u64, pos: usize) -> bool {
    signalling(ov, epoch).into_iter().any(|id| !bit(&signal_bits(ov, id, epoch), pos))
}

pub fn apply_signals(ov: &mut Ov, batch: &ReadyBatch) {
    apply_signals_in(ov, batch, SWITCHES)
}

fn apply_signals_in(ov: &mut Ov, batch: &ReadyBatch, switches: &[Switch]) {
    if batch.signals.is_empty() {
        return;
    }
    let wanted = signalling_in(ov, batch.epoch, switches);
    let Some(rota) = load_rota(ov, batch.epoch) else { return };
    let mut seen: Vec<u32> = Vec::new();
    for s in batch.signals.iter().take(MAX_SIGNALS) {
        if !wanted.contains(&s.switch) || seen.contains(&s.switch) {
            continue;
        }
        seen.push(s.switch);
        let Some(positions) = decode_members(&s.members).filter(|p| !p.is_empty()) else { continue };
        let pks: Option<Vec<Vec<u8>>> = positions
            .iter()
            .map(|p| {
                let addr = rota.members.get(*p as usize)?;
                let rec = load_rec(ov, addr)?;
                hex::decode(&rec.pop_key).ok().filter(|k| k.len() == 48)
            })
            .collect();
        let Some(pks) = pks else { continue };
        let Ok(sig) = hex::decode(&s.sig) else { continue };
        if !crate::bls_agg::verify_shared_aggregate(&sig, &pks, &signal_message(s.switch, batch.epoch, &rota.seed)) {
            continue;
        }
        let mut bits = signal_bits(ov, s.switch, batch.epoch);
        for p in positions {
            set_bit(&mut bits, p as usize);
        }
        ov.put(sig_key(s.switch, batch.epoch), bits);
    }
}

pub fn on_block(ov: &mut Ov, height: u64) {
    on_block_in(ov, height, SWITCHES)
}

fn on_block_in(ov: &mut Ov, height: u64, switches: &[Switch]) {
    let epoch = epoch_of(height);
    if switches.is_empty() || epoch_start(epoch) != height {
        return;
    }
    for s in switches.iter().filter(|s| s.earliest <= height) {
        if let Some(old) = epoch.checked_sub(KEEP_EPOCHS) {
            if ov.get(&sig_key(s.id, old)).is_some() {
                ov.del(sig_key(s.id, old));
            }
        }
        if active_from(ov, s.id).is_some() {
            continue;
        }
        let ready = tm_ready_set(ov, epoch);
        let signalled = signal_bits(ov, s.id, epoch);
        let both: Vec<u8> = ready.iter().enumerate().map(|(i, b)| b & signalled.get(i).copied().unwrap_or(0)).collect();
        let (n_ready, n_both) = (count(&ready), count(&both));
        let pass = n_ready >= MIN_COMMITTEE && n_both * 4 >= n_ready * 3;
        let before = ov.get(&run_key(s.id)).and_then(|v| u64_of(&v)).unwrap_or(0);
        let run = if pass { before + 1 } else { 0 };
        if run >= PASS_EPOCHS {
            let from = epoch_start(epoch + LEAD_EPOCHS);
            ov.put(on_key(s.id), from.to_le_bytes().to_vec());
            ov.del(run_key(s.id));
            eprintln!("[Rules] switch {} turns on at block {from}: the block makers proved they run it", s.id);
        } else if run > 0 {
            ov.put(run_key(s.id), run.to_le_bytes().to_vec());
        } else if before > 0 {
            ov.del(run_key(s.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drs::{encode_members, NodeRec};

    const TEST: &[Switch] = &[Switch { id: 7, earliest: 0 }];

    struct Net {
        sks: Vec<blst::min_pk::SecretKey>,
        addrs: Vec<String>,
    }

    fn net(ov: &mut Ov, n: usize) -> Net {
        let sks: Vec<_> = (0..n).map(|i| crate::bls_agg::derive_bls_key(&[i as u8 + 1; 32])).collect();
        let addrs: Vec<String> = (0..n).map(|i| format!("egot1sw{i}")).collect();
        for (i, a) in addrs.iter().enumerate() {
            let pop_key = hex::encode(crate::bls_agg::bls_pubkey(&sks[i]));
            crate::drs::save_rec_for_tests(ov, a, &NodeRec { idx: i as u64, pop_key, ..NodeRec::default() });
        }
        Net { sks, addrs }
    }

    fn epochs() -> u64 {
        epoch_of(crate::drs::SHORT_EPOCH_FROM_HEIGHT) + 10
    }

    fn seat(ov: &mut Ov, net: &Net, epoch: u64, ready: &[usize]) {
        crate::drs::seed_tm_rota_for_tests(ov, epoch, &net.addrs, ready);
    }

    fn signal(net: &Net, id: u32, epoch: u64, who: &[usize]) -> SwitchSignal {
        let sigs: Vec<Vec<u8>> = who.iter().map(|i| crate::bls_agg::sign_shared(&net.sks[*i], &signal_message(id, epoch, "s"))).collect();
        let ids: Vec<u64> = who.iter().map(|i| *i as u64).collect();
        SwitchSignal { switch: id, sig: hex::encode(crate::bls_agg::aggregate_shared(&sigs).unwrap()), members: encode_members(&ids) }
    }

    fn batch(epoch: u64, signals: Vec<SwitchSignal>) -> ReadyBatch {
        ReadyBatch { epoch, signals, ..ReadyBatch::default() }
    }

    #[test]
    fn old_nodes_read_new_ready_batches_and_old_batches_are_written_as_before() {
        #[derive(Deserialize, Serialize)]
        struct Old {
            epoch: u64,
            sig: String,
            members: String,
        }
        let new = ReadyBatch { epoch: 9, sig: "ab".into(), members: "AQ==".into(), signals: vec![SwitchSignal { switch: 1, sig: "cd".into(), members: "AA==".into() }] };
        let old: Old = serde_json::from_str(&serde_json::to_string(&new).unwrap()).unwrap();
        assert_eq!((old.epoch, old.sig.as_str(), old.members.as_str()), (9, "ab", "AQ=="));
        let plain = ReadyBatch { signals: vec![], ..new };
        assert_eq!(serde_json::to_string(&plain).unwrap(), serde_json::to_string(&Old { epoch: 9, sig: "ab".into(), members: "AQ==".into() }).unwrap());
        let back: ReadyBatch = serde_json::from_str(r#"{"epoch":9,"sig":"ab","members":"AQ=="}"#).unwrap();
        assert!(back.signals.is_empty());
    }

    #[test]
    fn a_switch_turns_on_only_after_three_of_four_ready_makers_signal_it_for_four_epochs() {
        let mut ov = Ov::memory();
        let n = net(&mut ov, 8);
        let e0 = epochs();
        let all: Vec<usize> = (0..8).collect();
        for k in 0..12 {
            seat(&mut ov, &n, e0 + k, &all);
        }
        ov.commit_memory();
        let six: Vec<usize> = (0..6).collect();
        let five: Vec<usize> = (0..5).collect();
        let plan: [&[usize]; 7] = [&six, &six, &six, &five, &six, &six, &six];
        for (k, who) in plan.iter().enumerate() {
            let e = e0 + k as u64;
            apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, who)]), TEST);
            on_block_in(&mut ov, epoch_start(e), TEST);
            ov.commit_memory();
            assert_eq!(active_from(&ov, 7), None, "epoch {k}: not yet");
        }
        let e = e0 + 7;
        apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, &six)]), TEST);
        on_block_in(&mut ov, epoch_start(e), TEST);
        ov.commit_memory();
        let from = epoch_start(e + LEAD_EPOCHS);
        assert_eq!(active_from(&ov, 7), Some(from), "five out of eight broke the run, then four passing epochs turned it on");
        assert!(!active_at(&ov, 7, from - 1) && active_at(&ov, 7, from));
    }

    #[test]
    fn too_few_ready_makers_never_turn_a_switch_on() {
        let mut ov = Ov::memory();
        let n = net(&mut ov, 4);
        let e0 = epochs();
        for k in 0..8 {
            seat(&mut ov, &n, e0 + k, &[0, 1]);
        }
        ov.commit_memory();
        for k in 0..8 {
            let e = e0 + k;
            apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, &[0, 1])]), TEST);
            on_block_in(&mut ov, epoch_start(e), TEST);
            ov.commit_memory();
        }
        assert_eq!(active_from(&ov, 7), None);
    }

    #[test]
    fn bad_unknown_and_early_signals_are_skipped_without_refusing_anything() {
        let mut ov = Ov::memory();
        let n = net(&mut ov, 4);
        let e = epochs();
        seat(&mut ov, &n, e, &[0, 1, 2, 3]);
        ov.commit_memory();
        let mut forged = signal(&n, 7, e, &[0, 1]);
        forged.members = encode_members(&[0, 1, 2]);
        let wrong_epoch = signal(&n, 7, e + 1, &[3]);
        let unknown = signal(&n, 99, e, &[0, 1, 2, 3]);
        apply_signals_in(&mut ov, &batch(e, vec![unknown, forged, wrong_epoch]), TEST);
        ov.commit_memory();
        assert!(signal_bits(&ov, 7, e).is_empty());
        assert!(signal_bits(&ov, 99, e).is_empty());
        let late: &[Switch] = &[Switch { id: 7, earliest: epoch_start(e) + 1 }];
        apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, &[0, 1, 2])]), late);
        ov.commit_memory();
        assert!(signal_bits(&ov, 7, e).is_empty(), "a switch is not counted before its earliest block");
        apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, &[0, 2])]), TEST);
        ov.commit_memory();
        assert!(bit(&signal_bits(&ov, 7, e), 0) && bit(&signal_bits(&ov, 7, e), 2) && !bit(&signal_bits(&ov, 7, e), 1));
    }

    #[test]
    fn once_on_only_makers_that_signal_are_drawn_for_a_while() {
        let mut ov = Ov::memory();
        let n = net(&mut ov, 6);
        let e = epochs();
        seat(&mut ov, &n, e, &[0, 1, 2, 3, 4, 5]);
        ov.put(on_key(7), epoch_start(e).to_le_bytes().to_vec());
        ov.commit_memory();
        apply_signals_in(&mut ov, &batch(e, vec![signal(&n, 7, e, &[0, 1, 3, 4])]), TEST);
        ov.commit_memory();
        let ready = tm_ready_set(&ov, e);
        assert_eq!(count(&eligible_in(&ov, e, ready.clone(), TEST)), 4);
        assert!(!bit(&eligible_in(&ov, e, ready.clone(), TEST), 2));
        assert_eq!(eligible_in(&ov, e - 1, ready.clone(), TEST), ready, "before the switch everyone ready is drawn");
        assert_eq!(eligible_in(&ov, e + FILTER_EPOCHS, ready.clone(), TEST), ready, "the filter ends after its window");
        assert_eq!(signalling_in(&ov, e + FILTER_EPOCHS - 1, TEST), vec![7]);
        assert!(signalling_in(&ov, e + FILTER_EPOCHS, TEST).is_empty());
        let mut thin = Ov::memory();
        let n2 = net(&mut thin, 4);
        seat(&mut thin, &n2, e, &[0, 1, 2, 3]);
        thin.put(on_key(7), epoch_start(e).to_le_bytes().to_vec());
        thin.commit_memory();
        apply_signals_in(&mut thin, &batch(e, vec![signal(&n2, 7, e, &[0, 1])]), TEST);
        thin.commit_memory();
        let ready = tm_ready_set(&thin, e);
        assert_eq!(eligible_in(&thin, e, ready.clone(), TEST), ready, "the filter never leaves fewer than three makers");
    }

    #[test]
    fn a_malformed_signal_field_never_makes_a_batch_unreadable() {
        let b: ReadyBatch = serde_json::from_str(r#"{"epoch":3,"sig":"ab","members":"AQ==","signals":"junk"}"#).unwrap();
        assert!(b.signals.is_empty());
        let b: ReadyBatch = serde_json::from_str(r#"{"epoch":3,"sig":"ab","members":"AQ==","signals":[{"switch":1,"sig":"cd","members":"AA=="},{"switch":"x"},7]}"#).unwrap();
        assert_eq!(b.signals, vec![SwitchSignal { switch: 1, sig: "cd".into(), members: "AA==".into() }]);
        let m: crate::p2p::P2PMessage = serde_json::from_str(r#"{"type":"drs_ready_tm","epoch":3,"pos":1,"sig":"ab","signals":{"bad":1}}"#).unwrap();
        assert!(matches!(m, crate::p2p::P2PMessage::DrsReadyTm { signals, .. } if signals.is_empty()));
        let m: crate::p2p::P2PMessage = serde_json::from_str(r#"{"type":"drs_ready_tm","epoch":3,"pos":1,"sig":"ab"}"#).unwrap();
        assert!(matches!(m, crate::p2p::P2PMessage::DrsReadyTm { signals, .. } if signals.is_empty()));
    }

    #[test]
    fn hosting_is_listed_but_cannot_start_before_it_is_released() {
        assert!(SWITCHES.iter().any(|s| s.id == HOSTING_SWITCH && s.earliest == u64::MAX));
        assert!(SWITCHES.iter().any(|s| s.id == GAME_SWITCH && s.earliest == u64::MAX));
        let mut ids: Vec<u32> = SWITCHES.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SWITCHES.len());
    }
}
