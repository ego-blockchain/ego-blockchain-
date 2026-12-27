use crate::chain_db::{ComputeCapacityOffer, ComputeReservation};
use std::collections::BTreeMap;
use std::sync::Mutex;

const CLOCK_SKEW_SECS: i64 = 300;
const KEEP_ENDED_SECS: i64 = 30 * 86_400;
const PAY_GRACE_MIN_SECS: i64 = 1_200;
const PAY_GRACE_MAX_SECS: i64 = 7_200;
const PAY_RECHECK_SECS: i64 = 5;
pub const UNPAID: &str = "The payment for this rental has not arrived";

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Book {
    #[serde(default)]
    offers: BTreeMap<String, ComputeCapacityOffer>,
    #[serde(default)]
    admitted: BTreeMap<String, ComputeReservation>,
}

static BOOK_LOCK: Mutex<()> = Mutex::new(());

fn book_path() -> std::path::PathBuf {
    crate::ledger::data_dir().join("compute_provider.json")
}

fn load() -> Book {
    std::fs::read(book_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn store(book: &Book) -> Result<(), String> {
    let bytes = serde_json::to_vec(book).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&book_path(), &bytes)
        .map_err(|e| format!("Could not save this machine's rental book: {e}"))
}

pub fn list_offer(offer: &ComputeCapacityOffer) -> Result<(), String> {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut book = load();
    book.offers.insert(offer.offer_id.clone(), offer.clone());
    store(&book)
}

pub fn withdraw_offer(offer_id: &str) {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut book = load();
    if book.offers.remove(offer_id).is_some() {
        let _ = store(&book);
    }
}

pub fn is_own_offer(offer_id: &str) -> bool {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load().offers.contains_key(offer_id)
}

pub fn end(reservation_id: &str, now: i64) {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut book = load();
    if let Some(r) = book.admitted.get_mut(reservation_id) {
        if r.expires_at > now {
            r.expires_at = now;
            r.status = "terminated".to_string();
            let _ = store(&book);
        }
    }
}

pub fn admit(
    reservation_id: &str,
    claimed: Option<&ComputeReservation>,
    renter: &str,
    me: &str,
    now: i64,
    uses_machine: bool,
) -> Result<ComputeReservation, String> {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut book = load();
    let (mut admitted, fresh) = decide(&book, reservation_id, claimed, renter, me, now)?;
    if fresh && crate::chain_db::get_compute_reservation(reservation_id).is_some_and(|r| r.status != "active") {
        return Err("This rental has ended.".into());
    }
    let starting = admitted.started_at.is_none() && uses_machine;
    if starting {
        let start = claimed
            .and_then(|r| r.started_at)
            .unwrap_or(now)
            .clamp(now - PAY_GRACE_MIN_SECS, now);
        let length = i64::try_from(admitted.duration_minutes).unwrap_or(i64::MAX).saturating_mul(60);
        admitted.started_at = Some(start);
        admitted.expires_at = start.saturating_add(length);
    }
    let since = if fresh { (admitted.created_at - CLOCK_SKEW_SECS).max(now - KEEP_ENDED_SECS) } else { admitted.created_at - CLOCK_SKEW_SECS };
    if !paid_up(&admitted, since, now) {
        return Err(format!("{UNPAID}. It can take a few seconds to be confirmed."));
    }
    if fresh || starting {
        book.admitted.retain(|_, r| r.expires_at.saturating_add(KEEP_ENDED_SECS) > now);
        book.admitted.insert(admitted.reservation_id.clone(), admitted.clone());
        store(&book)?;
    }
    if starting {
        let mut known = crate::chain_db::get_compute_reservation(reservation_id).unwrap_or_else(|| admitted.clone());
        known.started_at = admitted.started_at;
        known.expires_at = admitted.expires_at;
        known.last_heartbeat_at = now;
        crate::chain_db::upsert_compute_reservation(&known);
    }
    Ok(admitted)
}

pub fn is_live(reservation_id: &str, now: i64) -> bool {
    let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load().admitted.get(reservation_id).is_some_and(|r| r.expires_at > now)
}

pub fn unpaid_now(now: i64) -> Vec<String> {
    let running: Vec<ComputeReservation> = {
        let _held = BOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        load().admitted.into_values().filter(|r| r.expires_at > now && r.started_at.is_some()).collect()
    };
    running
        .into_iter()
        .filter(|r| !paid_up(r, r.created_at - CLOCK_SKEW_SECS, now))
        .map(|r| r.reservation_id)
        .collect()
}

#[derive(Clone, Copy)]
struct Seen {
    until: Option<i64>,
    at: i64,
}

fn paid_up(res: &ComputeReservation, since: i64, now: i64) -> bool {
    static SEEN: Mutex<BTreeMap<String, Seen>> = Mutex::new(BTreeMap::new());
    let start = res.started_at.unwrap_or(now);
    let key = format!("{}:{}", res.reservation_id, res.started_at.unwrap_or(0));
    let known = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied();
    let until = match known {
        Some(k) if k.until.is_some_and(|u| u >= now) || (k.at..k.at + PAY_RECHECK_SECS).contains(&now) => k.until,
        _ => {
            let paid = paid_total(res, since);
            let until = covered_until(res, paid, start);
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() >= 4_096 {
                seen.clear();
            }
            seen.insert(key, Seen { until, at: now });
            until
        }
    };
    until.is_some_and(|u| now <= u.saturating_add(grace_secs(res.duration_minutes)))
}

fn period_minutes(duration: u64) -> u64 {
    match duration {
        0..=59 => duration.max(1),
        60..=1_440 => 60,
        _ => 1_440,
    }
}

fn grace_secs(duration: u64) -> i64 {
    (period_minutes(duration) as i64 * 60 / 4).clamp(PAY_GRACE_MIN_SECS, PAY_GRACE_MAX_SECS)
}

fn covered_until(res: &ComputeReservation, paid: u64, start: i64) -> Option<i64> {
    let period = period_minutes(res.duration_minutes);
    let rate = ((res.total_cost_uegoc as u128 * period as u128) / res.duration_minutes.max(1) as u128).max(1) as u64;
    if paid >= res.total_cost_uegoc {
        return Some(i64::MAX);
    }
    let periods = paid / rate;
    (periods > 0).then(|| start.saturating_add((periods as i64).saturating_mul(period as i64 * 60)))
}

fn paid_total(res: &ComputeReservation, since: i64) -> u64 {
    #[cfg(test)]
    if let Some(paid) = tests::PAID.lock().unwrap_or_else(|e| e.into_inner()).get(&res.reservation_id) {
        return *paid;
    }
    paid_in(&crate::chain_db::txs_since(&res.provider_address, since), res)
}

fn paid_in(txs: &[crate::ledger::LedgerTx], res: &ComputeReservation) -> u64 {
    let prefix = format!("reservation_pay:{}:", res.reservation_id);
    let mut seen = std::collections::BTreeSet::new();
    txs.iter()
        .filter(|tx| tx.from == res.buyer_address && tx.to == res.provider_address)
        .filter(|tx| tx.memo.as_deref().is_some_and(|m| crate::commands::direct_pay::memo_body(m).starts_with(&prefix)))
        .filter(|tx| seen.insert(tx.hash.as_str()))
        .filter_map(|tx| match (res.paid_in_egusd, tx.tx_type.as_str()) {
            (true, "credits_pay") => crate::chain_db::parse_credits_pay_memo(&tx.memo),
            (false, "" | "transfer") => Some(tx.amount),
            _ => None,
        })
        .fold(0u64, u64::saturating_add)
}

fn decide(
    book: &Book,
    reservation_id: &str,
    claimed: Option<&ComputeReservation>,
    renter: &str,
    me: &str,
    now: i64,
) -> Result<(ComputeReservation, bool), String> {
    if let Some(known) = book.admitted.get(reservation_id) {
        if !crate::p2p::exec_addrs_match(&known.buyer_address, renter) {
            return Err("This key does not belong to the renter of this machine.".into());
        }
        if known.expires_at <= now {
            return Err("This rental has ended.".into());
        }
        return Ok((known.clone(), false));
    }

    let res = claimed.ok_or("This machine has no record of that rental.")?;
    if res.reservation_id != reservation_id {
        return Err("The rental id in the request does not match the rental.".into());
    }
    if !crate::p2p::exec_addrs_match(&res.buyer_address, renter) {
        return Err("This key does not belong to the renter of this machine.".into());
    }
    if !crate::p2p::exec_addrs_match(&res.provider_address, me) {
        return Err("This rental is for a different machine.".into());
    }
    if res.status != "active" {
        return Err(format!("This rental is {}.", res.status));
    }
    let offer = book
        .offers
        .get(&res.offer_id)
        .ok_or("This machine never listed the offer this rental names.")?;
    if (res.cpu_cores, res.ram_gb, res.gpu_count) != (offer.cpu_cores, offer.ram_gb, offer.gpu_count) {
        return Err("The rental asks for different hardware than the offer lists.".into());
    }
    let minutes = res.duration_minutes;
    if minutes < offer.min_duration_hours.saturating_mul(60)
        || minutes > offer.max_duration_hours.saturating_mul(60)
    {
        return Err("The rental length is outside what the offer allows.".into());
    }
    let listed = listed_price(offer, minutes, res.paid_in_egusd);
    if listed == 0 {
        return Err("This machine has no price in the currency this rental names.".into());
    }
    if res.total_cost_uegoc < listed {
        return Err("The rental pays less than the listed price.".into());
    }
    if res.created_at < offer.created_at - CLOCK_SKEW_SECS || res.created_at > now + CLOCK_SKEW_SECS {
        return Err("The rental was booked at an impossible time.".into());
    }
    let longest = i64::try_from(minutes).unwrap_or(i64::MAX).saturating_mul(60);
    let expires_at = res.expires_at.min(now.saturating_add(longest));
    if expires_at <= now {
        return Err("This rental has ended.".into());
    }
    if book.admitted.values().any(|r| r.offer_id == res.offer_id && r.expires_at > now) {
        return Err("Someone else is renting this machine right now.".into());
    }

    let mut admitted = res.clone();
    admitted.expires_at = expires_at;
    admitted.started_at = None;
    Ok((admitted, true))
}

fn listed_price(offer: &ComputeCapacityOffer, minutes: u64, in_credits: bool) -> u64 {
    if in_credits && offer.price_per_gpu_hour_credits == 0 && offer.price_per_core_hour_credits == 0 {
        let price_micro = (crate::p2p::get_egoc_price_usd() * 1_000_000.0) as u64;
        if price_micro == 0 {
            return 0;
        }
        let converted = crate::chain_db::credits_mint_amount(listed_price(offer, minutes, false), price_micro);
        return (converted - converted / 10).max(1);
    }
    let (per_gpu, per_core) = if in_credits {
        (offer.price_per_gpu_hour_credits, offer.price_per_core_hour_credits)
    } else {
        (offer.price_per_gpu_hour_uegoc, offer.price_per_core_hour_uegoc)
    };
    let hourly = per_gpu
        .saturating_mul(offer.gpu_count as u64)
        .saturating_add(per_core.saturating_mul(offer.cpu_cores as u64));
    hourly.saturating_mul(minutes) / 60
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub static PAID: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

    const ME: &str = "egot1provider";
    const RENTER: &str = "egot1renter";
    const NOW: i64 = 1_800_000_000;

    fn offer(id: &str) -> ComputeCapacityOffer {
        ComputeCapacityOffer {
            offer_id: id.into(),
            provider_address: ME.into(),
            cpu_cores: 4,
            ram_gb: 16,
            gpu_count: 1,
            gpu_vram_gb: 24,
            gpu_name: "RTX".into(),
            price_per_gpu_hour_uegoc: 2_000_000,
            price_per_core_hour_uegoc: 100_000,
            price_per_gpu_hour_credits: 100,
            price_per_core_hour_credits: 5,
            price_per_gpu_day_uegoc: 0,
            price_per_core_day_uegoc: 0,
            min_duration_hours: 1,
            max_duration_hours: 48,
            sla_uptime_pct: 99,
            available_from: NOW - 3_600,
            status: "open".into(),
            created_at: NOW - 3_600,
            bonded: false,
        }
    }

    fn rental(id: &str, offer_id: &str) -> ComputeReservation {
        ComputeReservation {
            reservation_id: id.into(),
            offer_id: offer_id.into(),
            buyer_address: RENTER.into(),
            provider_address: ME.into(),
            cpu_cores: 4,
            ram_gb: 16,
            gpu_count: 1,
            duration_minutes: 120,
            period_minutes: 60,
            period_rate_uegoc: 2_400_000,
            total_cost_uegoc: 4_800_000,
            collateral_uegoc: 0,
            status: "active".into(),
            created_at: NOW - 60,
            expires_at: NOW - 60 + 7_200,
            last_heartbeat_at: NOW - 60,
            periods_paid: 0,
            breach_count: 0,
            escrow_remaining: 4_800_000,
            days: 0,
            days_paid: 0,
            daily_rate_uegoc: 0,
            started_at: None,
            paid_in_egusd: false,
        }
    }

    fn book() -> Book {
        let mut b = Book::default();
        b.offers.insert("o1".into(), offer("o1"));
        b
    }

    fn try_admit(b: &Book, r: &ComputeReservation) -> Result<(ComputeReservation, bool), String> {
        decide(b, &r.reservation_id, Some(r), RENTER, ME, NOW)
    }

    #[test]
    fn a_rental_of_a_listed_machine_is_admitted() {
        let (r, fresh) = try_admit(&book(), &rental("r1", "o1")).unwrap();
        assert!(fresh);
        assert_eq!(r.expires_at, NOW - 60 + 7_200);
    }

    #[test]
    fn a_request_without_a_rental_is_refused() {
        let err = decide(&book(), "r1", None, RENTER, ME, NOW).unwrap_err();
        assert!(err.contains("no record"), "{err}");
    }

    #[test]
    fn an_offer_this_machine_never_listed_is_refused() {
        let err = try_admit(&book(), &rental("r1", "forged")).unwrap_err();
        assert!(err.contains("never listed"), "{err}");
        assert!(try_admit(&Book::default(), &rental("r1", "o1")).is_err());
    }

    #[test]
    fn a_rental_naming_another_machine_is_refused() {
        let mut r = rental("r1", "o1");
        r.provider_address = "egot1someoneelse".into();
        assert!(try_admit(&book(), &r).unwrap_err().contains("different machine"));
    }

    #[test]
    fn only_the_renter_key_can_use_a_rental() {
        let r = rental("r1", "o1");
        let err = decide(&book(), "r1", Some(&r), "egot1stranger", ME, NOW).unwrap_err();
        assert!(err.contains("does not belong"), "{err}");

        let mut b = book();
        b.admitted.insert("r1".into(), r.clone());
        assert!(decide(&b, "r1", None, "egot1stranger", ME, NOW).is_err());
        assert!(decide(&b, "r1", None, RENTER, ME, NOW).is_ok());
    }

    #[test]
    fn terms_must_match_the_listing() {
        let b = book();
        let mut more = rental("r1", "o1");
        more.cpu_cores = 64;
        assert!(try_admit(&b, &more).unwrap_err().contains("different hardware"));

        let mut cheap = rental("r1", "o1");
        cheap.total_cost_uegoc = 1;
        assert!(try_admit(&b, &cheap).unwrap_err().contains("less than the listed price"));

        let mut long = rental("r1", "o1");
        long.duration_minutes = 49 * 60;
        assert!(try_admit(&b, &long).unwrap_err().contains("length"));

        let mut early = rental("r1", "o1");
        early.created_at = NOW - 86_400;
        assert!(try_admit(&b, &early).unwrap_err().contains("impossible time"));

        let mut ended = rental("r1", "o1");
        ended.status = "terminated".into();
        assert!(try_admit(&b, &ended).is_err());
    }

    #[test]
    fn credit_rentals_are_priced_in_credits() {
        let mut r = rental("r1", "o1");
        r.paid_in_egusd = true;
        r.total_cost_uegoc = (100 + 4 * 5) * 2;
        assert!(try_admit(&book(), &r).is_ok());
        r.total_cost_uegoc -= 1;
        assert!(try_admit(&book(), &r).is_err());
    }

    #[test]
    fn a_claimed_expiry_cannot_outlast_the_rental() {
        let mut r = rental("r1", "o1");
        r.expires_at = NOW + 365 * 86_400;
        let (admitted, _) = try_admit(&book(), &r).unwrap();
        assert_eq!(admitted.expires_at, NOW + 120 * 60);
    }

    #[test]
    fn one_renter_holds_a_machine_at_a_time() {
        let mut b = book();
        b.admitted.insert("r1".into(), rental("r1", "o1"));
        let err = try_admit(&b, &rental("r2", "o1")).unwrap_err();
        assert!(err.contains("Someone else"), "{err}");

        b.admitted.get_mut("r1").unwrap().expires_at = NOW;
        assert!(try_admit(&b, &rental("r2", "o1")).is_ok());
    }

    #[test]
    fn an_admitted_rental_keeps_its_original_terms() {
        let mut b = book();
        b.admitted.insert("r1".into(), rental("r1", "o1"));
        let mut changed = rental("r1", "o1");
        changed.cpu_cores = 64;
        changed.expires_at = NOW + 365 * 86_400;
        let (r, fresh) = try_admit(&b, &changed).unwrap();
        assert!(!fresh);
        assert_eq!(r.cpu_cores, 4);
        assert_eq!(r.expires_at, NOW - 60 + 7_200);

        b.admitted.get_mut("r1").unwrap().expires_at = NOW - 1;
        assert!(try_admit(&b, &changed).unwrap_err().contains("ended"));
    }

    fn payment(id: &str, amount: u64, kind: &str, memo: &str) -> crate::ledger::LedgerTx {
        crate::ledger::LedgerTx {
            hash: id.into(),
            from: RENTER.into(),
            to: ME.into(),
            amount,
            tx_type: kind.into(),
            memo: Some(memo.into()),
            ..Default::default()
        }
    }

    #[test]
    fn only_real_payments_for_this_rental_count() {
        let r = rental("r1", "o1");
        let good = payment("a", 2_400_000, "", "reservation_pay:r1:1");
        let mut stranger = good.clone();
        stranger.hash = "b".into();
        stranger.from = "egot1other".into();
        let mut elsewhere = good.clone();
        elsewhere.hash = "c".into();
        elsewhere.to = "egot1other".into();
        let other_rental = payment("d", 9_000_000, "", "reservation_pay:r2:1");
        let credits = payment("e", 0, "credits_pay", "credits_pay:120:reservation_pay:r1:1");
        let odd_kind = payment("f", 9_000_000, "stake", "reservation_pay:r1:1");
        let txs = [good.clone(), good, stranger, elsewhere, other_rental, credits, odd_kind];
        assert_eq!(paid_in(&txs, &r), 2_400_000);

        let mut in_credits = r;
        in_credits.paid_in_egusd = true;
        assert_eq!(paid_in(&txs, &in_credits), 120);
    }

    #[test]
    fn a_token_payment_does_not_open_the_machine() {
        let r = rental("r1", "o1");
        assert_eq!(covered_until(&r, 0, NOW), None);
        assert_eq!(covered_until(&r, 1, NOW), None);
        assert_eq!(covered_until(&r, 2_399_999, NOW), None);
        assert_eq!(covered_until(&r, 2_400_000, NOW), Some(NOW + 3_600));
        assert_eq!(covered_until(&r, 4_800_000, NOW), Some(i64::MAX));
    }

    #[test]
    fn a_made_up_period_does_not_lower_the_first_payment() {
        let mut r = rental("r1", "o1");
        r.period_minutes = 1;
        r.period_rate_uegoc = 1;
        assert_eq!(covered_until(&r, 40_000, NOW), None);
    }

    #[test]
    fn a_rental_that_stops_paying_stops_after_the_grace() {
        let mut r = rental("grace", "o1");
        r.started_at = Some(NOW);
        PAID.lock().unwrap().insert("grace".into(), 2_400_000);
        assert!(paid_up(&r, 0, NOW));
        assert!(paid_up(&r, 0, NOW + 3_600 + 1_100));
        assert!(!paid_up(&r, 0, NOW + 3_600 + 1_300));
        PAID.lock().unwrap().insert("grace".into(), 4_800_000);
        assert!(paid_up(&r, 0, NOW + 3_600 + 1_400));
    }

    #[test]
    fn the_app_pays_enough_for_every_length_it_offers() {
        use crate::commands::direct_pay::period_amount;
        for (minutes, hourly) in [(1, 60), (30, 2_400), (60, 2_400_000), (90, 7), (150, 2_400_000), (1_440, 5), (1_500, 2_401), (10_080, 13)] {
            let period = if minutes < 60 { minutes } else if minutes <= 1_440 { 60 } else { 1_440 };
            let total = (hourly * minutes / 60u64).max(1);
            let mut r = rental("r1", "o1");
            r.duration_minutes = minutes;
            r.total_cost_uegoc = total;
            let count = (minutes / period).max(1);
            for rate in [hourly * period / 60, (total * period / minutes).max(1)] {
                let mut paid = 0;
                for n in 1..=count {
                    paid += period_amount(total, rate, n, count);
                    let until = covered_until(&r, paid, NOW).unwrap_or(0);
                    assert!(until >= NOW + (n * period * 60) as i64, "{minutes} min, period {n}, rate {rate}");
                }
            }
        }
    }

    #[test]
    fn a_free_claim_in_the_other_currency_is_refused() {
        let mut b = Book::default();
        let mut o = offer("o1");
        o.price_per_gpu_hour_uegoc = 0;
        o.price_per_core_hour_uegoc = 0;
        b.offers.insert("o1".into(), o);
        let mut r = rental("r1", "o1");
        r.total_cost_uegoc = 0;
        assert!(try_admit(&b, &r).unwrap_err().contains("no price"));
    }
}
