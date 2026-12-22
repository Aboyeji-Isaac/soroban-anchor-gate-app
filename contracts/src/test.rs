extern crate std;

use super::*;
use crate::types::{
    DisbursementCommitment, EscrowEntry, EscrowInitParams, FeeConfig, Milestone, MilestoneStatus,
};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events as _, Ledger as _},
    token::Client as TokenClient,
    token::StellarAssetClient,
    vec, Address, Bytes, BytesN, Env, Symbol, TryFromVal, Vec,
};

#[contract]
struct MockRateOracle;

#[contractimpl]
impl MockRateOracle {
    pub fn get_rate(env: Env, _token: Address) -> i128 {
        env.storage()
            .instance()
            .get(&symbol_short!("rate"))
            .unwrap()
    }
}

fn set_mock_rate(env: &Env, oracle: &Address, rate: i128) {
    env.as_contract(oracle, || {
        env.storage().instance().set(&symbol_short!("rate"), &rate);
    });
}

fn setup_test_env<'a>(
    env: &'a Env,
    initial_balance: i128,
) -> (
    EscrowGateClient<'a>,
    Address,
    Address,
    Address,
    Address,
    Address,
    Address,
    TokenClient<'a>,
    StellarAssetClient<'a>,
) {
    let admin = Address::generate(env);
    let treasury = Address::generate(env);
    let payer = Address::generate(env);
    let beneficiary = Address::generate(env);
    let anchor_addr = Address::generate(env);

    let token_admin = Address::generate(env);
    let token_contract = env.register_stellar_asset_contract_v2(token_admin);
    let token_client = TokenClient::new(env, &token_contract.address());
    let token_admin_client = StellarAssetClient::new(env, &token_contract.address());

    if initial_balance > 0 {
        token_admin_client.mint(&payer, &initial_balance);
    }

    let contract_id = env.register(EscrowGate, ());
    let client = EscrowGateClient::new(env, &contract_id);

    (
        client,
        contract_id,
        admin,
        treasury,
        payer,
        beneficiary,
        anchor_addr,
        token_client,
        token_admin_client,
    )
}

#[test]
fn test_init_success() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);

    let res = client.try_init(&admin, &treasury, &200);
    assert!(res.is_ok());

    // Verify instance storage reflects initialization parameters
    env.as_contract(&contract_id, || {
        let stored_admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        let stored_treasury: Address = env.storage().instance().get(&DataKey::Treasury).unwrap();
        let stored_fee: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap();
        let stored_counter: u64 = env
            .storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .unwrap();

        assert_eq!(stored_admin, admin);
        assert_eq!(stored_treasury, treasury);
        assert_eq!(stored_fee, 200);
        assert_eq!(stored_counter, 0);
    });
}

#[test]
fn test_init_duplicate_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);

    assert!(client.try_init(&admin, &treasury, &200).is_ok());

    let res = client.try_init(&admin, &treasury, &100);
    assert_eq!(res, Err(Ok(EscrowError::AlreadyInitialized)));
}

#[test]
fn test_init_excessive_fee_bps_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);

    // Max allowable is 250 bps (2.5%)
    let res = client.try_init(&admin, &treasury, &251);
    assert_eq!(res, Err(Ok(EscrowError::InvalidBps)));

    let res_max = client.try_init(&admin, &treasury, &250);
    assert!(res_max.is_ok());
}

#[test]
fn test_init_requires_auth() {
    let env = Env::default();
    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);

    // Calling init without mock_all_auths should verify admin authentication
    client.mock_all_auths().init(&admin, &treasury, &250);
    let auths = env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, admin);
}

#[test]
fn test_create_escrow_uninitialized_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, beneficiary, _, token_client, _) = setup_test_env(&env, 10_000);
    let profile_hash = BytesN::from_array(&env, &[1u8; 32]);

    let res = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &1_000,
        &profile_hash,
        &86400,
    );

    assert_eq!(res, Err(Ok(EscrowError::NotInitialized)));
}

#[test]
fn test_create_escrow_zero_or_negative_amount_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[2u8; 32]);

    let res_zero = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &0,
        &profile_hash,
        &86400,
    );
    assert_eq!(res_zero, Err(Ok(EscrowError::ZeroAmount)));

    let res_negative = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &-500,
        &profile_hash,
        &86400,
    );
    assert_eq!(res_negative, Err(Ok(EscrowError::ZeroAmount)));
}

#[test]
fn test_create_escrow_success_and_state_verification() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1_000_000);

    let profile_hash = BytesN::from_array(&env, &[3u8; 32]);
    let lock_duration = 3600u64;

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &20_000,
        &profile_hash,
        &lock_duration,
    );

    assert_eq!(escrow_id, 1);
    assert_eq!(token_client.balance(&contract_id), 20_000);
    assert_eq!(token_client.balance(&payer), 30_000);

    // Verify record in persistent storage
    env.as_contract(&contract_id, || {
        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env.storage().persistent().get(&key).unwrap();

        assert_eq!(record.payer, payer);
        assert_eq!(record.beneficiary, beneficiary);
        assert_eq!(record.token, token_client.address);
        assert_eq!(record.amount, 20_000);
        assert_eq!(record.profile_hash, profile_hash);
        assert_eq!(record.status, EscrowStatus::Funded);
        assert_eq!(record.unlock_timestamp, 1_000_000 + lock_duration);
    });
}

#[test]
fn test_create_escrow_counter_increments_deterministically() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &150);

    let profile_hash = BytesN::from_array(&env, &[4u8; 32]);

    let id1 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &1000,
    );
    let id2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &1000,
    );
    let id3 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &1000,
    );

    assert_eq!(id1, 1);
    assert_eq!(id2, 2);
    assert_eq!(id3, 3);
}

#[test]
fn test_release_to_anchor_by_payer() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200); // 2% fee

    let profile_hash = BytesN::from_array(&env, &[5u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &5000,
    );

    // Release by payer
    let res = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert!(res.is_ok());

    // 2% of 10,000 = 200 to treasury, 9,800 to anchor
    assert_eq!(token_client.balance(&treasury), 200);
    assert_eq!(token_client.balance(&anchor_addr), 9_800);
    assert_eq!(token_client.balance(&contract_id), 0);

    // Verify record status Disbursed
    env.as_contract(&contract_id, || {
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(escrow_id))
            .unwrap();
        assert_eq!(record.status, EscrowStatus::Disbursed);
    });
}

#[test]
fn test_release_to_anchor_by_admin() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[6u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &5000,
    );

    // Release by admin is authorized
    let res = client.try_release_to_anchor(&escrow_id, &admin, &anchor_addr);
    assert!(res.is_ok());

    assert_eq!(token_client.balance(&treasury), 200);
    assert_eq!(token_client.balance(&anchor_addr), 9_800);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_release_to_anchor_unauthorized_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[7u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &5000,
    );

    let unauthorized_caller = Address::generate(&env);
    let res = client.try_release_to_anchor(&escrow_id, &unauthorized_caller, &anchor_addr);
    assert_eq!(res, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_release_to_anchor_missing_escrow_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, _, anchor_addr, _, _) = setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let res = client.try_release_to_anchor(&999, &payer, &anchor_addr);
    assert_eq!(res, Err(Ok(EscrowError::EscrowNotFound)));
}

#[test]
fn test_release_to_anchor_duplicate_release_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[8u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &5000,
    );

    assert!(client
        .try_release_to_anchor(&escrow_id, &payer, &anchor_addr)
        .is_ok());

    let res_second = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert_eq!(res_second, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_release_fee_math_zero_and_max_supported_bps() {
    let env = Env::default();
    env.mock_all_auths();

    // Zero fee (0 bps)
    {
        let (
            client,
            contract_id,
            admin,
            treasury,
            payer,
            beneficiary,
            anchor_addr,
            token_client,
            _,
        ) = setup_test_env(&env, 20_000);
        client.init(&admin, &treasury, &0);

        let profile_hash = BytesN::from_array(&env, &[9u8; 32]);
        let escrow_id = client.create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &10_000,
            &profile_hash,
            &5000,
        );

        client.release_to_anchor(&escrow_id, &payer, &anchor_addr);
        assert_eq!(token_client.balance(&treasury), 0);
        assert_eq!(token_client.balance(&anchor_addr), 10_000);
        assert_eq!(token_client.balance(&contract_id), 0);
    }

    // Max fee (250 bps / 2.5%) with rounding check
    {
        let (
            client,
            contract_id,
            admin,
            treasury,
            payer,
            beneficiary,
            anchor_addr,
            token_client,
            _,
        ) = setup_test_env(&env, 20_000);
        client.init(&admin, &treasury, &250);

        let profile_hash = BytesN::from_array(&env, &[10u8; 32]);
        // 9,999 stroops at 2.5% = 249 fee, 9,750 remainder
        let escrow_id = client.create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &9_999,
            &profile_hash,
            &5000,
        );

        client.release_to_anchor(&escrow_id, &payer, &anchor_addr);
        assert_eq!(token_client.balance(&treasury), 249);
        assert_eq!(token_client.balance(&anchor_addr), 9_750);
        assert_eq!(token_client.balance(&contract_id), 0);
    }
}

#[test]
fn test_refund_before_unlock_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 500);

    let profile_hash = BytesN::from_array(&env, &[11u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &1000, // unlock at 1500
    );

    // Attempt refund at timestamp 1499
    env.ledger().with_mut(|l| l.timestamp = 1499);
    let res = client.try_refund(&escrow_id);
    assert_eq!(res, Err(Ok(EscrowError::UnlockTimeNotReached)));
}

#[test]
fn test_refund_after_unlock_success() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1000);

    let profile_hash = BytesN::from_array(&env, &[12u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500, // unlock at 1500
    );

    assert_eq!(token_client.balance(&payer), 10_000);
    assert_eq!(token_client.balance(&contract_id), 10_000);

    // Advance past unlock time
    env.ledger().with_mut(|l| l.timestamp = 1500);

    let res = client.try_refund(&escrow_id);
    assert!(res.is_ok());

    // 100% of amount returned to payer
    assert_eq!(token_client.balance(&payer), 20_000);
    assert_eq!(token_client.balance(&contract_id), 0);

    // Verify record status Refunded
    env.as_contract(&contract_id, || {
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(escrow_id))
            .unwrap();
        assert_eq!(record.status, EscrowStatus::Refunded);
    });
}

#[test]
fn test_refund_duplicate_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1000);

    let profile_hash = BytesN::from_array(&env, &[13u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    env.ledger().with_mut(|l| l.timestamp = 1500);
    assert!(client.try_refund(&escrow_id).is_ok());

    let res_second = client.try_refund(&escrow_id);
    assert_eq!(res_second, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_release_after_refund_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1000);

    let profile_hash = BytesN::from_array(&env, &[14u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    env.ledger().with_mut(|l| l.timestamp = 1500);
    client.refund(&escrow_id);

    let res = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert_eq!(res, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_refund_after_release_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1000);

    let profile_hash = BytesN::from_array(&env, &[15u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    client.release_to_anchor(&escrow_id, &payer, &anchor_addr);

    // Advance timestamp past lock
    env.ledger().with_mut(|l| l.timestamp = 2000);

    let res = client.try_refund(&escrow_id);
    assert_eq!(res, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_event_schemas_emitted() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 30_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1000);

    let profile_hash = BytesN::from_array(&env, &[16u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Inspect created event
    let events = env.events().all();
    let created_event = events
        .iter()
        .find(|e| {
            if e.0 != contract_id || e.1.len() != 2 {
                return false;
            }
            let topic: Result<Symbol, _> = Symbol::try_from_val(&env, &e.1.get(0).unwrap());
            topic == Ok(symbol_short!("created"))
        })
        .expect("created event not found");

    let event_escrow_id: u64 = u64::try_from_val(&env, &created_event.1.get(1).unwrap()).unwrap();
    assert_eq!(event_escrow_id, escrow_id);

    // Release to anchor and inspect disbursed event
    client.release_to_anchor(&escrow_id, &payer, &anchor_addr);

    let events = env.events().all();
    let disbursed_event = events
        .iter()
        .find(|e| {
            if e.0 != contract_id || e.1.len() != 2 {
                return false;
            }
            let topic: Result<Symbol, _> = Symbol::try_from_val(&env, &e.1.get(0).unwrap());
            topic == Ok(Symbol::new(&env, "disbursed"))
        })
        .expect("disbursed event not found");

    let disbursed_id: u64 = u64::try_from_val(&env, &disbursed_event.1.get(1).unwrap()).unwrap();
    assert_eq!(disbursed_id, escrow_id);

    // Create a second escrow to verify refunded event
    let escrow_id_2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &200,
    );
    env.ledger().with_mut(|l| l.timestamp = 1300);
    client.refund(&escrow_id_2);

    let events = env.events().all();
    let refunded_event = events
        .iter()
        .find(|e| {
            if e.0 != contract_id || e.1.len() != 2 {
                return false;
            }
            let topic: Result<Symbol, _> = Symbol::try_from_val(&env, &e.1.get(0).unwrap());
            topic == Ok(Symbol::new(&env, "refunded"))
        })
        .expect("refunded event not found");

    let refunded_id: u64 = u64::try_from_val(&env, &refunded_event.1.get(1).unwrap()).unwrap();
    assert_eq!(refunded_id, escrow_id_2);
}

#[test]
fn test_create_escrow_overflow_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[16u8; 32]);

    // Test timestamp overflow: current_time (1000) + lock_duration (u64::MAX) overflows
    env.ledger().with_mut(|l| l.timestamp = 1000);
    let res_overflow = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &u64::MAX,
    );
    assert_eq!(res_overflow, Err(Ok(EscrowError::ArithmeticOverflow)));
}

#[test]
fn test_whitelist_unauthorized_caller_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, _, _, token_client, _) = setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let res = client.try_set_token_whitelist(&payer, &token_client.address, &true);
    assert_eq!(res, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_whitelist_enforcement_and_unauthorized_token_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    // Create a second non-whitelisted token
    let other_token_admin = Address::generate(&env);
    let other_token_contract = env.register_stellar_asset_contract_v2(other_token_admin);
    let other_token_admin_client = StellarAssetClient::new(&env, &other_token_contract.address());
    let other_token_client = TokenClient::new(&env, &other_token_contract.address());
    other_token_admin_client.mint(&payer, &10_000);

    // Whitelist the primary token
    assert!(client.is_token_whitelisted(&token_client.address));
    client.set_token_whitelist(&admin, &token_client.address, &true);
    assert!(client.is_token_whitelisted(&token_client.address));
    assert!(!client.is_token_whitelisted(&other_token_client.address));

    let profile_hash = BytesN::from_array(&env, &[7u8; 32]);

    // Attempting escrow with non-whitelisted token must fail
    let res_rejected = client.try_create_escrow(
        &payer,
        &beneficiary,
        &other_token_client.address,
        &5_000,
        &profile_hash,
        &100,
    );
    assert_eq!(res_rejected, Err(Ok(EscrowError::TokenNotWhitelisted)));

    // Escrow with whitelisted token must succeed
    let res_ok = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &100,
    );
    assert!(res_ok.is_ok());
}

#[test]
fn test_resolve_dispute_unauthorized_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[9u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &100,
    );

    // Non-admin cannot resolve dispute
    let res = client.try_resolve_dispute(&escrow_id, &payer, &5_000, &5_000);
    assert_eq!(res, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_resolve_dispute_invalid_split_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[9u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &100,
    );

    // Splits that don't sum to 10_000 must fail
    let res_under = client.try_resolve_dispute(&escrow_id, &admin, &4_000, &5_000);
    assert_eq!(res_under, Err(Ok(EscrowError::InvalidDisputeSplit)));

    let res_over = client.try_resolve_dispute(&escrow_id, &admin, &6_000, &5_000);
    assert_eq!(res_over, Err(Ok(EscrowError::InvalidDisputeSplit)));
}

#[test]
fn test_resolve_dispute_success_split() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[12u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &100,
    );

    assert_eq!(token_client.balance(&payer), 0);
    assert_eq!(token_client.balance(&beneficiary), 0);
    assert_eq!(token_client.balance(&contract_id), 10_000);

    // Split 60% to payer (6000 bps) and 40% to beneficiary (4000 bps)
    let res = client.try_resolve_dispute(&escrow_id, &admin, &6_000, &4_000);
    assert!(res.is_ok());

    assert_eq!(token_client.balance(&payer), 6_000);
    assert_eq!(token_client.balance(&beneficiary), 4_000);
    assert_eq!(token_client.balance(&contract_id), 0);

    // Record should reflect Disputed status
    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disputed);

    // Further operations on disputed escrow must fail with InvalidStatus
    let res_dup = client.try_resolve_dispute(&escrow_id, &admin, &5_000, &5_000);
    assert_eq!(res_dup, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_getters_and_metadata() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &250);

    assert_eq!(client.get_admin(), admin);
    assert_eq!(client.get_treasury(), treasury);
    assert_eq!(client.get_fee_bps(), 250);
    assert_eq!(client.get_counter(), 0);

    let profile_hash = BytesN::from_array(&env, &[25u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &500,
    );

    assert_eq!(client.get_counter(), 1);
    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.payer, payer);
    assert_eq!(record.beneficiary, beneficiary);
    assert_eq!(record.amount, 5_000);
    assert_eq!(record.status, EscrowStatus::Funded);
}

// ============================================================================
// Issue #70 — Beneficiary payout split to multiple bank-account commitments
// ============================================================================

fn commitment(env: &Env, recipient: &Address, amount: i128, tag: u8) -> DisbursementCommitment {
    DisbursementCommitment {
        recipient: recipient.clone(),
        amount,
        commitment_hash: BytesN::from_array(env, &[tag; 32]),
    }
}

/// Initializes the contract with `fee_bps` and funds a single escrow of `amount`.
fn setup_funded_escrow<'a>(
    env: &'a Env,
    fee_bps: u32,
    amount: i128,
) -> (
    EscrowGateClient<'a>,
    Address,
    Address,
    Address,
    Address,
    TokenClient<'a>,
    u64,
) {
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(env, amount);
    client.init(&admin, &treasury, &fee_bps);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &amount,
        &BytesN::from_array(env, &[42u8; 32]),
        &1_000,
    );
    (
        client,
        contract_id,
        admin,
        treasury,
        payer,
        token_client,
        escrow_id,
    )
}

#[test]
fn test_release_split_payout_and_anchor_fee_legs() {
    let env = Env::default();
    env.mock_all_auths();

    // 2% protocol fee: 10_000 -> 200 treasury, 9_800 distributable.
    let (client, contract_id, _, treasury, payer, token_client, escrow_id) =
        setup_funded_escrow(&env, 200, 10_000);

    let customer_bank = Address::generate(&env);
    let anchor_fee_account = Address::generate(&env);

    // 90% payout / 10% anchor fee of the distributable balance.
    let legs = vec![
        &env,
        commitment(&env, &customer_bank, 8_820, 1),
        commitment(&env, &anchor_fee_account, 980, 2),
    ];
    client.release_split(&escrow_id, &payer, &legs);

    assert_eq!(token_client.balance(&treasury), 200);
    assert_eq!(token_client.balance(&customer_bank), 8_820);
    assert_eq!(token_client.balance(&anchor_fee_account), 980);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
}

#[test]
fn test_release_split_zero_fee_multi_leg() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, _, treasury, payer, token_client, escrow_id) =
        setup_funded_escrow(&env, 0, 9_000);

    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let c = Address::generate(&env);
    let legs = vec![
        &env,
        commitment(&env, &a, 3_000, 1),
        commitment(&env, &b, 5_999, 2),
        commitment(&env, &c, 1, 3),
    ];
    client.release_split(&escrow_id, &payer, &legs);

    assert_eq!(token_client.balance(&treasury), 0);
    assert_eq!(token_client.balance(&a), 3_000);
    assert_eq!(token_client.balance(&b), 5_999);
    assert_eq!(token_client.balance(&c), 1);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_release_split_same_recipient_multiple_commitments() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, token_client, escrow_id) = setup_funded_escrow(&env, 0, 1_000);

    // One anchor wallet can settle several distinct bank commitments.
    let anchor = Address::generate(&env);
    let legs = vec![
        &env,
        commitment(&env, &anchor, 400, 1),
        commitment(&env, &anchor, 600, 2),
    ];
    client.release_split(&escrow_id, &payer, &legs);
    assert_eq!(token_client.balance(&anchor), 1_000);
}

#[test]
fn test_release_split_by_admin() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, _, _, token_client, escrow_id) = setup_funded_escrow(&env, 100, 10_000);

    let recipient = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &recipient, 9_900, 1)];
    client.release_split(&escrow_id, &admin, &legs);
    assert_eq!(token_client.balance(&recipient), 9_900);
}

#[test]
fn test_release_split_requires_caller_auth() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, 1_000);
    let recipient = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &recipient, 1_000, 1)];
    client.release_split(&escrow_id, &payer, &legs);

    let auths = env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, payer);
}

#[test]
fn test_release_split_unauthorized_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, _, _, escrow_id) = setup_funded_escrow(&env, 0, 1_000);
    let stranger = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &stranger, 1_000, 1)];

    let res = client.try_release_split(&escrow_id, &stranger, &legs);
    assert_eq!(res, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_release_split_missing_escrow_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, _) = setup_funded_escrow(&env, 0, 1_000);
    let recipient = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &recipient, 1_000, 1)];

    let res = client.try_release_split(&999, &payer, &legs);
    assert_eq!(res, Err(Ok(EscrowError::EscrowNotFound)));
}

#[test]
fn test_release_split_uninitialized_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, _, _, _) = setup_test_env(&env, 0);
    let recipient = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &recipient, 1_000, 1)];

    let res = client.try_release_split(&1, &payer, &legs);
    assert_eq!(res, Err(Ok(EscrowError::NotInitialized)));
}

#[test]
fn test_release_split_empty_commitments_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, 1_000);
    let legs: Vec<DisbursementCommitment> = Vec::new(&env);

    let res = client.try_release_split(&escrow_id, &payer, &legs);
    assert_eq!(res, Err(Ok(EscrowError::EmptyDisbursement)));
}

#[test]
fn test_release_split_max_commitments_boundary() {
    let env = Env::default();
    env.mock_all_auths();

    let max = MAX_DISBURSEMENT_COMMITMENTS as i128;

    // MAX + 1 legs is rejected.
    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, (max + 1) * 100);
    let mut too_many = Vec::new(&env);
    for i in 0..(max + 1) {
        too_many.push_back(commitment(&env, &Address::generate(&env), 100, i as u8));
    }
    let res = client.try_release_split(&escrow_id, &payer, &too_many);
    assert_eq!(res, Err(Ok(EscrowError::TooManyDisbursements)));

    // Exactly MAX legs succeeds.
    let env2 = Env::default();
    env2.mock_all_auths();
    let (client2, contract_id2, _, _, payer2, token2, escrow_id2) =
        setup_funded_escrow(&env2, 0, max * 100);
    let mut exactly_max = Vec::new(&env2);
    for i in 0..max {
        exactly_max.push_back(commitment(&env2, &Address::generate(&env2), 100, i as u8));
    }
    client2.release_split(&escrow_id2, &payer2, &exactly_max);
    assert_eq!(token2.balance(&contract_id2), 0);
}

#[test]
fn test_release_split_zero_or_negative_leg_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, 1_000);
    let a = Address::generate(&env);
    let b = Address::generate(&env);

    let zero_leg = vec![
        &env,
        commitment(&env, &a, 1_000, 1),
        commitment(&env, &b, 0, 2),
    ];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &zero_leg),
        Err(Ok(EscrowError::InvalidDisbursementAmount))
    );

    // A negative leg that "balances" an over-allocated leg must not slip through.
    let negative_leg = vec![
        &env,
        commitment(&env, &a, 1_500, 1),
        commitment(&env, &b, -500, 2),
    ];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &negative_leg),
        Err(Ok(EscrowError::InvalidDisbursementAmount))
    );
}

#[test]
fn test_release_split_total_mismatch_rejected_and_state_untouched() {
    let env = Env::default();
    env.mock_all_auths();

    // 1% fee: 10_000 -> 100 fee, 9_900 distributable.
    let (client, contract_id, _, treasury, payer, token_client, escrow_id) =
        setup_funded_escrow(&env, 100, 10_000);
    let a = Address::generate(&env);
    let b = Address::generate(&env);

    // Under-allocation by one stroop.
    let under = vec![
        &env,
        commitment(&env, &a, 9_000, 1),
        commitment(&env, &b, 899, 2),
    ];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &under),
        Err(Ok(EscrowError::DisbursementMismatch))
    );

    // Over-allocation by one stroop.
    let over = vec![
        &env,
        commitment(&env, &a, 9_000, 1),
        commitment(&env, &b, 901, 2),
    ];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &over),
        Err(Ok(EscrowError::DisbursementMismatch))
    );

    // Full gross amount ignores the protocol fee and is therefore a mismatch.
    let gross = vec![&env, commitment(&env, &a, 10_000, 1)];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &gross),
        Err(Ok(EscrowError::DisbursementMismatch))
    );

    // No funds moved, escrow still funded and still releasable.
    assert_eq!(token_client.balance(&contract_id), 10_000);
    assert_eq!(token_client.balance(&treasury), 0);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);

    let exact = vec![&env, commitment(&env, &a, 9_900, 1)];
    client.release_split(&escrow_id, &payer, &exact);
    assert_eq!(token_client.balance(&a), 9_900);
}

#[test]
fn test_release_split_sum_overflow_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, 1_000);
    let a = Address::generate(&env);
    let legs = vec![
        &env,
        commitment(&env, &a, i128::MAX, 1),
        commitment(&env, &a, 1, 2),
    ];
    assert_eq!(
        client.try_release_split(&escrow_id, &payer, &legs),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );
}

#[test]
fn test_release_split_terminal_state_transitions_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 30_000);
    client.init(&admin, &treasury, &0);
    let hash = BytesN::from_array(&env, &[7u8; 32]);
    let recipient = Address::generate(&env);
    let legs = vec![&env, commitment(&env, &recipient, 10_000, 1)];

    // Split -> split / release / refund all rejected.
    let id1 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &0,
    );
    client.release_split(&id1, &payer, &legs);
    assert_eq!(
        client.try_release_split(&id1, &payer, &legs),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        client.try_release_to_anchor(&id1, &payer, &anchor),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(client.try_refund(&id1), Err(Ok(EscrowError::InvalidStatus)));

    // Release -> split rejected.
    let id2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &0,
    );
    client.release_to_anchor(&id2, &payer, &anchor);
    assert_eq!(
        client.try_release_split(&id2, &payer, &legs),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Refund -> split rejected.
    let id3 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &0,
    );
    client.refund(&id3);
    assert_eq!(
        client.try_release_split(&id3, &payer, &legs),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_release_split_emits_per_leg_tracking_events() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);
    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let c = Address::generate(&env);
    let legs = vec![
        &env,
        commitment(&env, &a, 5_000, 0xA1),
        commitment(&env, &b, 3_800, 0xB2),
        commitment(&env, &c, 1_000, 0xC3),
    ];
    client.release_split(&escrow_id, &payer, &legs);

    let split_topic = Symbol::new(&env, "split_disb");
    let events = env.events().all();
    let split_events: std::vec::Vec<_> = events
        .iter()
        .filter(|e| {
            e.0 == contract_id
                && e.1.len() == 3
                && Symbol::try_from_val(&env, &e.1.get(0).unwrap()) == Ok(split_topic.clone())
        })
        .collect();
    assert_eq!(split_events.len(), 3);

    for (expected_index, event) in split_events.iter().enumerate() {
        let id: u64 = u64::try_from_val(&env, &event.1.get(1).unwrap()).unwrap();
        let index: u32 = u32::try_from_val(&env, &event.1.get(2).unwrap()).unwrap();
        let (recipient, amount, hash): (Address, i128, BytesN<32>) =
            <(Address, i128, BytesN<32>)>::try_from_val(&env, &event.2).unwrap();

        let expected = legs.get(expected_index as u32).unwrap();
        assert_eq!(id, escrow_id);
        assert_eq!(index, expected_index as u32);
        assert_eq!(recipient, expected.recipient);
        assert_eq!(amount, expected.amount);
        assert_eq!(hash, expected.commitment_hash);
    }

    // Summary event remains compatible with existing `disbursed` indexers.
    let disbursed = events
        .iter()
        .find(|e| {
            e.0 == contract_id
                && e.1.len() == 2
                && Symbol::try_from_val(&env, &e.1.get(0).unwrap())
                    == Ok(Symbol::new(&env, "disbursed"))
        })
        .expect("summary disbursed event not found");
    let (profile_hash, total): (BytesN<32>, i128) =
        <(BytesN<32>, i128)>::try_from_val(&env, &disbursed.2).unwrap();
    assert_eq!(profile_hash, BytesN::from_array(&env, &[42u8; 32]));
    assert_eq!(total, 9_800);
}

// ============================================================================
// Issue #256 — Payer and beneficiary escrow ID indexes
// ============================================================================

#[test]
fn test_escrow_indexes_return_created_ids_for_payer_and_beneficiary() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, payer) = setup_many_escrows(&env, 5);
    let beneficiary = client.get_escrow(&1).beneficiary;

    assert_eq!(
        client.get_escrows_by_payer(&payer, &0, &5),
        vec![&env, 1u64, 2, 3, 4, 5]
    );
    assert_eq!(
        client.get_escrows_by_beneficiary(&beneficiary, &0, &5),
        vec![&env, 1u64, 2, 3, 4, 5]
    );
}

#[test]
fn test_escrow_indexes_handle_zero_limit_and_out_of_range_offsets() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, payer) = setup_many_escrows(&env, 3);
    let beneficiary = client.get_escrow(&1).beneficiary;

    assert_eq!(client.get_escrows_by_payer(&payer, &0, &0).len(), 0);
    assert_eq!(
        client
            .get_escrows_by_beneficiary(&beneficiary, &0, &0)
            .len(),
        0
    );
    assert_eq!(client.get_escrows_by_payer(&payer, &3, &5).len(), 0);
    assert_eq!(
        client
            .get_escrows_by_beneficiary(&beneficiary, &3, &5)
            .len(),
        0
    );
    assert_eq!(
        client
            .get_escrows_by_payer(&payer, &u64::MAX, &u32::MAX)
            .len(),
        0
    );
}

#[test]
fn test_escrow_indexes_support_offsets_and_page_boundaries() {
    let env = Env::default();
    env.mock_all_auths();

    let total = u64::from(MAX_PAGE_SIZE) + 5;
    let (client, _, payer) = setup_many_escrows(&env, total);
    let beneficiary = client.get_escrow(&1).beneficiary;

    assert_eq!(
        client.get_escrows_by_payer(&payer, &2, &3),
        vec![&env, 3u64, 4, 5]
    );

    let first_page = client.get_escrows_by_payer(&payer, &0, &MAX_PAGE_SIZE);
    assert_eq!(first_page.len(), MAX_PAGE_SIZE);
    assert_eq!(first_page.first().unwrap(), 1);
    assert_eq!(first_page.last().unwrap(), u64::from(MAX_PAGE_SIZE));

    assert_eq!(
        client.get_escrows_by_payer(&payer, &u64::from(MAX_PAGE_SIZE), &10),
        vec![
            &env,
            (u64::from(MAX_PAGE_SIZE) + 1),
            (u64::from(MAX_PAGE_SIZE) + 2),
            (u64::from(MAX_PAGE_SIZE) + 3),
            (u64::from(MAX_PAGE_SIZE) + 4),
            (u64::from(MAX_PAGE_SIZE) + 5),
        ]
    );

    assert_eq!(
        client
            .get_escrows_by_beneficiary(&beneficiary, &0, &u32::MAX)
            .len(),
        MAX_PAGE_SIZE
    );
}

#[test]
fn test_escrow_indexes_clamp_limit_to_hard_maximum() {
    let env = Env::default();
    env.mock_all_auths();

    let total = u64::from(MAX_PAGE_SIZE) + 10;
    let (client, _, payer) = setup_many_escrows(&env, total);

    assert_eq!(
        client.get_escrows_by_payer(&payer, &0, &u32::MAX).len(),
        MAX_PAGE_SIZE
    );
    assert_eq!(
        client
            .get_escrows_by_payer(&payer, &0, &(MAX_PAGE_SIZE + 1))
            .len(),
        MAX_PAGE_SIZE
    );
    assert_eq!(
        client
            .get_escrows_by_payer(&payer, &u64::from(MAX_PAGE_SIZE), &10)
            .len(),
        10
    );
}

#[test]
fn test_escrow_indexes_include_batch_created_escrows() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, _, _, token_client, _) = setup_test_env(&env, 30_000);
    client.init(&admin, &treasury, &0);

    let beneficiary_one = Address::generate(&env);
    let beneficiary_two = Address::generate(&env);
    let beneficiary_three = Address::generate(&env);

    let items = vec![
        &env,
        make_batch_init_param(
            &env,
            &payer,
            &beneficiary_one,
            &token_client.address,
            1_000,
            1,
        ),
        make_batch_init_param(
            &env,
            &payer,
            &beneficiary_two,
            &token_client.address,
            1_000,
            2,
        ),
        make_batch_init_param(
            &env,
            &payer,
            &beneficiary_three,
            &token_client.address,
            1_000,
            3,
        ),
    ];

    assert_eq!(client.batch_create_escrows(&items), vec![&env, 1u64, 2, 3]);
    assert_eq!(
        client.get_escrows_by_payer(&payer, &0, &10),
        vec![&env, 1u64, 2, 3]
    );
    assert_eq!(
        client.get_escrows_by_beneficiary(&beneficiary_one, &0, &10),
        vec![&env, 1u64]
    );
    assert_eq!(
        client.get_escrows_by_beneficiary(&beneficiary_two, &0, &10),
        vec![&env, 2u64]
    );
    assert_eq!(
        client.get_escrows_by_beneficiary(&beneficiary_three, &0, &10),
        vec![&env, 3u64]
    );
}

#[test]
fn test_escrow_beneficiary_index_filters_reassigned_escrow() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, old_beneficiary, _, token_client, _) =
        setup_test_env(&env, 30_000);
    client.init(&admin, &treasury, &0);

    let first_id = client.create_escrow(
        &payer,
        &old_beneficiary,
        &token_client.address,
        &1_000,
        &BytesN::from_array(&env, &[0x31; 32]),
        &0,
    );
    let second_id = client.create_escrow(
        &payer,
        &old_beneficiary,
        &token_client.address,
        &1_000,
        &BytesN::from_array(&env, &[0x32; 32]),
        &0,
    );

    let new_beneficiary = Address::generate(&env);
    client.update_beneficiary(&first_id, &payer, &new_beneficiary);

    assert_eq!(
        client.get_escrows_by_beneficiary(&old_beneficiary, &0, &10),
        vec![&env, second_id]
    );
    assert_eq!(
        client.get_escrows_by_beneficiary(&new_beneficiary, &0, &10),
        vec![&env, first_id]
    );
    assert_eq!(
        client.get_escrows_by_payer(&payer, &0, &10),
        vec![&env, first_id, second_id]
    );
}

// ============================================================================
// Issue #72 — Paginated, immutable audit-trail export
// ============================================================================

/// Initializes the contract and creates `count` escrows of 100 units each.
fn setup_many_escrows(env: &Env, count: u64) -> (EscrowGateClient<'_>, Address, Address) {
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(env, (count as i128) * 100);
    client.init(&admin, &treasury, &0);
    for i in 0..count {
        client.create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &100,
            &BytesN::from_array(env, &[(i % 256) as u8; 32]),
            &0,
        );
    }
    (client, admin, payer)
}

fn page_ids(page: &Vec<EscrowEntry>) -> std::vec::Vec<u64> {
    page.iter().map(|e| e.escrow_id).collect()
}

#[test]
fn test_paginated_uninitialized_and_empty_contract() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);
    assert_eq!(client.get_escrows_paginated(&1, &10).len(), 0);

    client.init(&admin, &treasury, &0);
    assert_eq!(client.get_escrows_paginated(&1, &10).len(), 0);
    assert_eq!(client.get_escrows_paginated(&0, &50).len(), 0);
}

#[test]
fn test_paginated_first_page_matches_get_escrow() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _) = setup_many_escrows(&env, 5);
    let page = client.get_escrows_paginated(&1, &3);
    assert_eq!(page_ids(&page), std::vec![1, 2, 3]);
    for entry in page.iter() {
        assert_eq!(entry.record, client.get_escrow(&entry.escrow_id));
    }
}

#[test]
fn test_paginated_start_zero_treated_as_first_id() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _) = setup_many_escrows(&env, 3);
    assert_eq!(
        client.get_escrows_paginated(&0, &10),
        client.get_escrows_paginated(&1, &10)
    );
    assert_eq!(
        page_ids(&client.get_escrows_paginated(&0, &10)),
        std::vec![1, 2, 3]
    );
}

#[test]
fn test_paginated_zero_limit_returns_empty() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _) = setup_many_escrows(&env, 3);
    assert_eq!(client.get_escrows_paginated(&1, &0).len(), 0);
}

#[test]
fn test_paginated_tail_and_out_of_range_boundaries() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _) = setup_many_escrows(&env, 5);
    // Page straddling the end is truncated, not padded.
    assert_eq!(
        page_ids(&client.get_escrows_paginated(&4, &10)),
        std::vec![4, 5]
    );
    // start_id == counter yields exactly the last escrow.
    assert_eq!(
        page_ids(&client.get_escrows_paginated(&5, &10)),
        std::vec![5]
    );
    // start_id beyond counter yields an empty page.
    assert_eq!(client.get_escrows_paginated(&6, &10).len(), 0);
    // Extreme inputs never panic or overflow.
    assert_eq!(client.get_escrows_paginated(&u64::MAX, &u32::MAX).len(), 0);
}

#[test]
fn test_paginated_limit_clamped_to_hard_maximum() {
    let env = Env::default();
    env.mock_all_auths();

    let total = (MAX_PAGE_SIZE as u64) + 10;
    let (client, _, _) = setup_many_escrows(&env, total);

    let page = client.get_escrows_paginated(&1, &u32::MAX);
    assert_eq!(page.len(), MAX_PAGE_SIZE);
    assert_eq!(page.first().unwrap().escrow_id, 1);
    assert_eq!(page.last().unwrap().escrow_id, MAX_PAGE_SIZE as u64);

    let exactly_max = client.get_escrows_paginated(&1, &MAX_PAGE_SIZE);
    assert_eq!(exactly_max.len(), MAX_PAGE_SIZE);

    let over_max = client.get_escrows_paginated(&1, &(MAX_PAGE_SIZE + 1));
    assert_eq!(over_max.len(), MAX_PAGE_SIZE);
}

#[test]
fn test_paginated_full_traversal_is_contiguous_and_complete() {
    let env = Env::default();
    env.mock_all_auths();

    let total = 23u64;
    let (client, _, _) = setup_many_escrows(&env, total);

    let mut seen = std::vec::Vec::new();
    let mut cursor = 1u64;
    let mut pages = 0;
    loop {
        let page = client.get_escrows_paginated(&cursor, &7);
        if page.is_empty() {
            break;
        }
        pages += 1;
        cursor = page.last().unwrap().escrow_id + 1;
        seen.extend(page_ids(&page));
    }

    assert_eq!(pages, 4); // 7 + 7 + 7 + 2
    assert_eq!(seen, (1..=total).collect::<std::vec::Vec<u64>>());
}

#[test]
fn test_paginated_reflects_lifecycle_transitions() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, payer) = setup_many_escrows(&env, 3);
    let anchor = Address::generate(&env);
    client.release_to_anchor(&1, &payer, &anchor);
    client.refund(&2);

    let page = client.get_escrows_paginated(&1, &3);
    assert_eq!(page.get(0).unwrap().record.status, EscrowStatus::Disbursed);
    assert_eq!(page.get(1).unwrap().record.status, EscrowStatus::Refunded);
    assert_eq!(page.get(2).unwrap().record.status, EscrowStatus::Funded);
}

#[test]
fn test_paginated_query_is_read_only() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _) = setup_many_escrows(&env, 2);
    let before_counter = client.get_counter();
    let before = client.get_escrows_paginated(&1, &2);

    let _ = client.get_escrows_paginated(&1, &50);
    assert_eq!(client.get_counter(), before_counter);
    assert_eq!(client.get_escrows_paginated(&1, &2), before);
    // No auth is required for the audit read path.
    let _ = client.get_escrows_paginated(&1, &2);
    assert_eq!(env.auths().len(), 0);
}

// ============================================================================
// Issue #71 — Gas profiling harness (Soroban budget metering)
// ============================================================================
//
// Every top-level contract invocation resets the host budget, so reading
// `env.cost_estimate().budget()` immediately after a client call yields the
// CPU instructions and memory bytes metered for exactly that invocation
// (including nested SAC token transfers and auth checks).
//
// Reproduce the table in `docs/gas-benchmarks.md` with:
//   cargo test gas_benchmark -- --nocapture --test-threads=1

/// Stellar mainnet per-transaction CPU instruction limit (Protocol 22).
const MAINNET_TX_MAX_CPU_INSTRUCTIONS: u64 = 100_000_000;
/// Stellar mainnet per-transaction memory limit (Protocol 22): 40 MiB.
const MAINNET_TX_MAX_MEMORY_BYTES: u64 = 41_943_040;
/// "Comfortable" headroom target: every entrypoint must stay below this share
/// of the mainnet limits even in its worst-case payload configuration, leaving
/// room for the Wasm VM instantiation overhead that native test registration
/// does not meter.
const COMFORT_MARGIN_PERCENT: u64 = 25;

struct GasSample {
    entrypoint: &'static str,
    payload: std::string::String,
    cpu: u64,
    mem: u64,
}

/// Captures the budget of the invocation that just completed and asserts it
/// fits within the mainnet limits with the required headroom.
fn record_gas(env: &Env, entrypoint: &'static str, payload: &str) -> GasSample {
    let budget = env.cost_estimate().budget();
    let sample = GasSample {
        entrypoint,
        payload: payload.into(),
        cpu: budget.cpu_instruction_cost(),
        mem: budget.memory_bytes_cost(),
    };

    assert!(sample.cpu > 0, "{entrypoint}: CPU metering returned zero");
    assert!(
        sample.mem > 0,
        "{entrypoint}: memory metering returned zero"
    );
    assert!(
        sample.cpu * 100 <= MAINNET_TX_MAX_CPU_INSTRUCTIONS * COMFORT_MARGIN_PERCENT,
        "{entrypoint} ({payload}): {} CPU instructions exceeds {COMFORT_MARGIN_PERCENT}% of mainnet limit",
        sample.cpu
    );
    assert!(
        sample.mem * 100 <= MAINNET_TX_MAX_MEMORY_BYTES * COMFORT_MARGIN_PERCENT,
        "{entrypoint} ({payload}): {} memory bytes exceeds {COMFORT_MARGIN_PERCENT}% of mainnet limit",
        sample.mem
    );
    sample
}

fn print_gas_table(title: &str, samples: &[GasSample]) {
    std::println!("\n### {title}\n");
    std::println!(
        "| Entrypoint | Payload | CPU Instructions | Memory (Bytes) | % CPU Limit | % Mem Limit |"
    );
    std::println!("| :--- | :--- | ---: | ---: | ---: | ---: |");
    for s in samples {
        std::println!(
            "| `{}` | {} | {} | {} | {:.3}% | {:.3}% |",
            s.entrypoint,
            s.payload,
            s.cpu,
            s.mem,
            (s.cpu as f64) * 100.0 / (MAINNET_TX_MAX_CPU_INSTRUCTIONS as f64),
            (s.mem as f64) * 100.0 / (MAINNET_TX_MAX_MEMORY_BYTES as f64),
        );
    }
}

#[test]
fn test_gas_benchmark_metering_resets_per_invocation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 0);

    client.init(&admin, &treasury, &200);
    let init_cpu = env.cost_estimate().budget().cpu_instruction_cost();

    // A trivial getter must cost far less than `init`, proving the budget is
    // scoped to the most recent invocation rather than cumulative.
    client.get_fee_bps();
    let getter_cpu = env.cost_estimate().budget().cpu_instruction_cost();
    assert!(getter_cpu > 0);
    assert!(getter_cpu < init_cpu);
}

#[test]
fn test_gas_benchmark_core_lifecycle_entrypoints() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, token_admin) =
        setup_test_env(&env, 1_000_000);
    let hash = BytesN::from_array(&env, &[9u8; 32]);
    let mut samples = std::vec::Vec::new();

    client.init(&admin, &treasury, &200);
    samples.push(record_gas(&env, "init", "fee_bps=200"));

    client.set_token_whitelist(&admin, &token_client.address, &true);
    samples.push(record_gas(&env, "set_token_whitelist", "1 token"));

    client.is_token_whitelisted(&token_client.address);
    samples.push(record_gas(&env, "is_token_whitelisted", "whitelist active"));

    let id_release = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &100,
    );
    samples.push(record_gas(&env, "create_escrow", "whitelisted token"));

    client.release_to_anchor(&id_release, &payer, &anchor);
    samples.push(record_gas(&env, "release_to_anchor", "fee + payout"));

    let id_refund = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &100,
    );
    env.ledger().with_mut(|l| l.timestamp += 200);
    client.refund(&id_refund);
    samples.push(record_gas(&env, "refund", "after unlock"));

    let id_dispute = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &100,
    );
    client.resolve_dispute(&id_dispute, &admin, &4_000, &6_000);
    samples.push(record_gas(&env, "resolve_dispute", "40/60 split"));

    client.get_escrow(&id_dispute);
    samples.push(record_gas(&env, "get_escrow", "1 record"));

    client.get_counter();
    samples.push(record_gas(&env, "get_counter", "-"));
    client.get_admin();
    samples.push(record_gas(&env, "get_admin", "-"));
    client.get_treasury();
    samples.push(record_gas(&env, "get_treasury", "-"));
    client.get_fee_bps();
    samples.push(record_gas(&env, "get_fee_bps", "-"));

    // Keep the token admin alive for the whole benchmark environment.
    let _ = token_admin;
    print_gas_table("Core lifecycle entrypoints", &samples);
}

#[test]
fn test_gas_benchmark_release_split_scaling() {
    let mut samples = std::vec::Vec::new();
    let mut previous_cpu = 0u64;

    for legs in [1u32, 2, 5, MAX_DISBURSEMENT_COMMITMENTS] {
        let env = Env::default();
        env.mock_all_auths();
        let amount = (legs as i128) * 1_000;
        let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 0, amount);

        let mut commitments = Vec::new(&env);
        for i in 0..legs {
            commitments.push_back(commitment(&env, &Address::generate(&env), 1_000, i as u8));
        }
        client.release_split(&escrow_id, &payer, &commitments);
        let sample = record_gas(
            &env,
            "release_split",
            &std::format!("legs={legs}, fee_bps=0"),
        );

        // Cost must grow with payload size: each leg adds a transfer + event.
        assert!(
            sample.cpu > previous_cpu,
            "release_split CPU did not scale with leg count"
        );
        previous_cpu = sample.cpu;
        samples.push(sample);
    }

    // Worst case with an additional treasury fee transfer.
    let env = Env::default();
    env.mock_all_auths();
    let legs = MAX_DISBURSEMENT_COMMITMENTS;
    let (client, _, _, _, payer, _, escrow_id) =
        setup_funded_escrow(&env, MAX_FEE_BPS, (legs as i128) * 10_000);
    let mut commitments = Vec::new(&env);
    for i in 0..legs {
        commitments.push_back(commitment(&env, &Address::generate(&env), 9_750, i as u8));
    }
    client.release_split(&escrow_id, &payer, &commitments);
    samples.push(record_gas(
        &env,
        "release_split",
        &std::format!("legs={legs}, fee_bps=250 (worst case)"),
    ));

    print_gas_table("release_split payload scaling", &samples);
}

#[test]
fn test_gas_benchmark_paginated_query_scaling() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, _) = setup_many_escrows(&env, MAX_PAGE_SIZE as u64);
    let mut samples = std::vec::Vec::new();
    let mut previous_cpu = 0u64;

    for limit in [1u32, 10, 25, MAX_PAGE_SIZE] {
        let page = client.get_escrows_paginated(&1, &limit);
        assert_eq!(page.len(), limit);
        let sample = record_gas(
            &env,
            "get_escrows_paginated",
            &std::format!("limit={limit}"),
        );
        assert!(
            sample.cpu > previous_cpu,
            "pagination CPU did not scale with page size"
        );
        previous_cpu = sample.cpu;
        samples.push(sample);
    }

    // Oversized request is clamped, so it must cost no more than a max page.
    let max_page_cpu = previous_cpu;
    client.get_escrows_paginated(&1, &u32::MAX);
    let clamped = record_gas(
        &env,
        "get_escrows_paginated",
        "limit=u32::MAX (clamped to 50)",
    );
    assert!(clamped.cpu <= max_page_cpu + max_page_cpu / 100);
    samples.push(clamped);

    print_gas_table("get_escrows_paginated payload scaling", &samples);
}

// =========================================================================
// Issue 51: Clawback-Aware Token Compatibility Layer Tests
// =========================================================================

#[test]
fn test_clawback_flag_management_and_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, token_client, _) = setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    // Initial state: clawback tokens allowed, token clawback flag is false
    assert!(client.is_allow_clawback_tokens());
    assert!(!client.is_token_clawback_enabled(&token_client.address));

    // Admin sets clawback flag
    assert!(client
        .try_set_token_clawback_flag(&admin, &token_client.address, &true)
        .is_ok());
    assert!(client.is_token_clawback_enabled(&token_client.address));

    // Non-admin cannot set clawback flag
    let err = client.try_set_token_clawback_flag(&payer, &token_client.address, &false);
    assert_eq!(err, Err(Ok(EscrowError::Unauthorized)));

    // Admin toggles allow_clawback_tokens
    assert!(client.try_set_allow_clawback_tokens(&admin, &false).is_ok());
    assert!(!client.is_allow_clawback_tokens());

    // Non-admin cannot toggle allow_clawback_tokens
    let err_allow = client.try_set_allow_clawback_tokens(&payer, &true);
    assert_eq!(err_allow, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_clawback_disallowed_token_rejected_in_create_escrow() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    // Mark token as having clawback enabled
    client.set_token_clawback_flag(&admin, &token_client.address, &true);

    // Protocol disallows clawback-enabled tokens
    client.set_allow_clawback_tokens(&admin, &false);

    let profile_hash = BytesN::from_array(&env, &[11u8; 32]);
    let res = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &1000,
    );
    assert_eq!(res, Err(Ok(EscrowError::ClawbackNotAllowed)));

    // Re-enable clawback tokens allowed
    client.set_allow_clawback_tokens(&admin, &true);
    let res_ok = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &1000,
    );
    assert!(res_ok.is_ok());
}

#[test]
fn test_handle_clawback_adjusts_record_and_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[12u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &1000,
    );

    // Partial clawback: 3,000 clawed back
    let res = client.try_handle_clawback(&escrow_id, &3_000);
    assert!(res.is_ok());

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.amount, 7_000);
    assert_eq!(record.status, EscrowStatus::Funded);

    // Full remaining clawback: 7,000 clawed back
    let res_full = client.try_handle_clawback(&escrow_id, &7_000);
    assert!(res_full.is_ok());

    let record_after = client.get_escrow(&escrow_id);
    assert_eq!(record_after.amount, 0);
    assert_eq!(record_after.status, EscrowStatus::Refunded);

    // Attempting clawback on terminal status returns InvalidStatus
    let res_terminal = client.try_handle_clawback(&escrow_id, &1_000);
    assert_eq!(res_terminal, Err(Ok(EscrowError::InvalidStatus)));

    // Zero amount returns ZeroAmount
    let res_zero = client.try_handle_clawback(&escrow_id, &0);
    assert_eq!(res_zero, Err(Ok(EscrowError::ZeroAmount)));
}

#[test]
fn test_sync_clawback_with_external_sac_clawback() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[13u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &1000,
    );

    // Simulate external clawback from contract balance:
    env.as_contract(&contract_id, || {
        token_client.transfer(&contract_id, &admin, &2_500);
    });
    assert_eq!(token_client.balance(&contract_id), 7_500);

    // Contract syncs the clawback discrepancy
    let deficit = client.sync_clawback(&escrow_id);
    assert_eq!(deficit, 2_500);

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.amount, 7_500);

    // Second sync with no new clawback returns 0
    let deficit_zero = client.sync_clawback(&escrow_id);
    assert_eq!(deficit_zero, 0);
}

#[test]
fn test_release_to_anchor_graceful_clawback_handling() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, anchor_addr, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200); // 2% fee

    let profile_hash = BytesN::from_array(&env, &[14u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &Address::generate(&env),
        &token_client.address,
        &10_000,
        &profile_hash,
        &1000,
    );

    // Simulate external clawback of 4,000 from contract
    env.as_contract(&contract_id, || {
        token_client.transfer(&contract_id, &admin, &4_000);
    });
    assert_eq!(token_client.balance(&contract_id), 6_000);

    // release_to_anchor succeeds gracefully!
    // Distributable balance is 6,000. 2% fee = 120, anchor payout = 5,880.
    let res = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert!(res.is_ok());

    assert_eq!(token_client.balance(&treasury), 120);
    assert_eq!(token_client.balance(&anchor_addr), 5_880);
    assert_eq!(token_client.balance(&contract_id), 0);

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disbursed);
}

#[test]
fn test_claim_refund_graceful_clawback_handling() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[15u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &Address::generate(&env),
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Simulate external clawback of 3,500
    env.as_contract(&contract_id, || {
        token_client.transfer(&contract_id, &admin, &3_500);
    });

    env.ledger().with_mut(|l| l.timestamp = 2_000);

    let payer_balance_before = token_client.balance(&payer);
    let res = client.try_claim_refund(&escrow_id, &payer);
    assert!(res.is_ok());

    // Payer receives remaining 6,500
    assert_eq!(token_client.balance(&payer), payer_balance_before + 6_500);
    assert_eq!(token_client.balance(&contract_id), 0);
}

// =========================================================================
// Issue 52: Decentralized Keeper Incentives Tests
// =========================================================================

#[test]
fn test_keeper_bounty_bps_settings() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 0);
    client.init(&admin, &treasury, &200);

    // Default keeper bounty is 0 bps
    assert_eq!(client.get_keeper_bounty_bps(), 0);

    // Admin configures 20 bps (0.20%)
    assert!(client.try_set_keeper_bounty_bps(&admin, &20).is_ok());
    assert_eq!(client.get_keeper_bounty_bps(), 20);

    // Non-admin setting bounty is rejected
    let res_unauth = client.try_set_keeper_bounty_bps(&payer, &25);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));

    // Exceeding maximum allowed 1000 bps is rejected
    let res_excess = client.try_set_keeper_bounty_bps(&admin, &1001);
    assert_eq!(res_excess, Err(Ok(EscrowError::InvalidBps)));
}

#[test]
fn test_keeper_claim_refund_allocates_bounty() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 200_000);
    client.init(&admin, &treasury, &200);

    // 20 bps = 0.20% keeper bounty
    client.set_keeper_bounty_bps(&admin, &20);

    let profile_hash = BytesN::from_array(&env, &[16u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &100_000,
        &profile_hash,
        &1_000,
    );

    let keeper = Address::generate(&env);
    assert_eq!(token_client.balance(&keeper), 0);
    let payer_balance_before = token_client.balance(&payer);

    // Advance time past lock duration
    env.ledger().with_mut(|l| l.timestamp = 2_000);

    // Keeper executes refund liquidation
    let res = client.try_claim_refund(&escrow_id, &keeper);
    assert!(res.is_ok());

    // Keeper receives 20 bps of 100,000 = 200
    assert_eq!(token_client.balance(&keeper), 200);
    // Payer receives remainder = 99,800
    assert_eq!(token_client.balance(&payer), payer_balance_before + 99_800);
    assert_eq!(token_client.balance(&contract_id), 0);

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Refunded);
}

#[test]
fn test_payer_claim_refund_receives_full_amount_no_bounty() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 200_000);
    client.init(&admin, &treasury, &200);
    client.set_keeper_bounty_bps(&admin, &50); // 50 bps

    let profile_hash = BytesN::from_array(&env, &[17u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &100_000,
        &profile_hash,
        &1_000,
    );

    let payer_balance_before = token_client.balance(&payer);
    env.ledger().with_mut(|l| l.timestamp = 2_000);

    // Payer claims their own refund: receives 100% without bounty deduction
    let res = client.try_claim_refund(&escrow_id, &payer);
    assert!(res.is_ok());

    assert_eq!(token_client.balance(&payer), payer_balance_before + 100_000);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_keeper_claim_refund_before_unlock_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200);
    client.set_keeper_bounty_bps(&admin, &20);

    let profile_hash = BytesN::from_array(&env, &[18u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &50_000,
        &profile_hash,
        &5_000,
    );

    let keeper = Address::generate(&env);
    // Timestamp is 0, unlock timestamp is 5000 -> rejected
    let res = client.try_claim_refund(&escrow_id, &keeper);
    assert_eq!(res, Err(Ok(EscrowError::UnlockTimeNotReached)));
}

// =========================================================================
// Issue 53: Upgradeable Contract Proxy Pattern & Migration Hooks Tests
// =========================================================================

#[test]
fn test_upgrade_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 0);
    client.init(&admin, &treasury, &200);

    let dummy_hash = BytesN::from_array(&env, &[99u8; 32]);

    // Non-admin attempting to upgrade is rejected
    let res_unauth = client.try_upgrade(&payer, &dummy_hash);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_migration_hook_and_versioning() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 0);
    client.init(&admin, &treasury, &200);

    // Default version is 1
    assert_eq!(client.get_version(), 1);

    // Non-admin migration rejected
    let res_unauth = client.try_migrate(&payer, &2);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));

    // Migrating to same or lower version rejected
    let res_downgrade = client.try_migrate(&admin, &1);
    assert_eq!(res_downgrade, Err(Ok(EscrowError::MigrationFailed)));

    // Admin migrates to version 2
    let res_ok = client.try_migrate(&admin, &2);
    assert!(res_ok.is_ok());
    assert_eq!(client.get_version(), 2);

    // Next migration to version 3
    assert!(client.try_migrate(&admin, &3).is_ok());
    assert_eq!(client.get_version(), 3);
}

#[test]
fn test_escrow_records_accessible_after_migration() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[19u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &25_000,
        &profile_hash,
        &1_000,
    );

    // Contract undergoes schema migration
    client.migrate(&admin, &2);
    assert_eq!(client.get_version(), 2);

    // Escrow record remains fully accessible
    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.amount, 25_000);
    assert_eq!(record.payer, payer);
    assert_eq!(record.status, EscrowStatus::Funded);

    // Escrow export includes record intact
    let page = client.get_escrows_paginated(&1, &10);
    assert_eq!(page.len(), 1);
    assert_eq!(page.get(0).unwrap().escrow_id, escrow_id);

    // Execution on existing escrow succeeds after migration
    let res_release = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert!(res_release.is_ok());

    let disbursed_record = client.get_escrow(&escrow_id);
    assert_eq!(disbursed_record.status, EscrowStatus::Disbursed);
}

// =========================================================================
// Issue 59: Multi-Token Whitelist Management with Administrative Voting Tests
// =========================================================================

#[test]
fn test_multi_admin_management() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin1, treasury, payer, _, _, _, _) = setup_test_env(&env, 0);
    client.init(&admin1, &treasury, &200);

    let admin2 = Address::generate(&env);
    let admin3 = Address::generate(&env);

    assert_eq!(client.get_admin_count(), 1);
    assert!(client.is_admin(&admin1));
    assert!(!client.is_admin(&admin2));

    // Admin 1 adds Admin 2
    assert!(client.try_add_admin(&admin1, &admin2).is_ok());
    assert_eq!(client.get_admin_count(), 2);
    assert!(client.is_admin(&admin2));

    // Adding existing admin returns AdminAlreadyExists
    let res_dup = client.try_add_admin(&admin1, &admin2);
    assert_eq!(res_dup, Err(Ok(EscrowError::AdminAlreadyExists)));

    // Non-admin cannot add admin
    let res_unauth = client.try_add_admin(&payer, &admin3);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));

    // Admin 2 adds Admin 3
    assert!(client.try_add_admin(&admin2, &admin3).is_ok());
    assert_eq!(client.get_admin_count(), 3);

    // Admin 1 removes Admin 3
    assert!(client.try_remove_admin(&admin1, &admin3).is_ok());
    assert_eq!(client.get_admin_count(), 2);
    assert!(!client.is_admin(&admin3));

    // Removing non-existent admin returns AdminNotFound
    let res_not_found = client.try_remove_admin(&admin1, &admin3);
    assert_eq!(res_not_found, Err(Ok(EscrowError::AdminNotFound)));

    // Admin 1 removes Admin 2
    assert!(client.try_remove_admin(&admin1, &admin2).is_ok());
    assert_eq!(client.get_admin_count(), 1);

    // Cannot remove the last remaining admin
    let res_last = client.try_remove_admin(&admin1, &admin1);
    assert_eq!(res_last, Err(Ok(EscrowError::CannotRemoveLastAdmin)));
}

#[test]
fn test_two_step_whitelist_voting_flow() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin1, treasury, payer, _, _, _, _) = setup_test_env(&env, 0);
    client.init(&admin1, &treasury, &200);

    let admin2 = Address::generate(&env);
    client.add_admin(&admin1, &admin2);

    let token_admin = Address::generate(&env);
    let new_token = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();

    // Enable whitelist active by whitelisting primary token first
    client.set_token_whitelist(&admin1, &Address::generate(&env), &true);
    assert!(!client.is_token_whitelisted(&new_token));

    // Non-admin proposal rejected
    let res_unauth_prop = client.try_propose_token_whitelist(&payer, &new_token, &true);
    assert_eq!(res_unauth_prop, Err(Ok(EscrowError::Unauthorized)));

    // Admin 1 proposes whitelisting new token
    let prop_id = client.propose_token_whitelist(&admin1, &new_token, &true);
    assert_eq!(prop_id, 1);

    let proposal = client.get_proposal(&prop_id);
    assert_eq!(proposal.token, new_token);
    assert!(proposal.whitelisted);
    assert_eq!(proposal.proposer, admin1);
    assert!(!proposal.executed);

    // Token is NOT whitelisted yet
    assert!(!client.is_token_whitelisted(&new_token));

    // Non-admin confirmation rejected
    let res_unauth_conf = client.try_confirm_token_whitelist(&payer, &prop_id);
    assert_eq!(res_unauth_conf, Err(Ok(EscrowError::Unauthorized)));

    // Admin 1 confirming own proposal rejected (requires 2 distinct admin signatures!)
    let res_self_conf = client.try_confirm_token_whitelist(&admin1, &prop_id);
    assert_eq!(
        res_self_conf,
        Err(Ok(EscrowError::CannotConfirmOwnProposal))
    );

    // Admin 2 confirms proposal
    let res_ok = client.try_confirm_token_whitelist(&admin2, &prop_id);
    assert!(res_ok.is_ok());

    // Token is now whitelisted!
    assert!(client.is_token_whitelisted(&new_token));

    // Confirming already executed proposal rejected
    let res_dup_conf = client.try_confirm_token_whitelist(&admin2, &prop_id);
    assert_eq!(res_dup_conf, Err(Ok(EscrowError::ProposalAlreadyExecuted)));

    // Invalid proposal ID returns ProposalNotFound
    let res_missing = client.try_confirm_token_whitelist(&admin2, &999);
    assert_eq!(res_missing, Err(Ok(EscrowError::ProposalNotFound)));
}

#[test]
fn test_delisting_token_does_not_brick_existing_open_escrows() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin1, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin1, &treasury, &200);

    let admin2 = Address::generate(&env);
    client.add_admin(&admin1, &admin2);

    // Whitelist token via voting
    let prop_whitelist = client.propose_token_whitelist(&admin1, &token_client.address, &true);
    client.confirm_token_whitelist(&admin2, &prop_whitelist);
    assert!(client.is_token_whitelisted(&token_client.address));

    // Create an open escrow with the whitelisted token
    let profile_hash = BytesN::from_array(&env, &[20u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &20_000,
        &profile_hash,
        &1_000,
    );

    // Admin 1 and Admin 2 vote to DELIST the token
    let prop_delist = client.propose_token_whitelist(&admin1, &token_client.address, &false);
    client.confirm_token_whitelist(&admin2, &prop_delist);
    assert!(!client.is_token_whitelisted(&token_client.address));

    // New escrows with the delisted token are rejected
    let res_new_escrow = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &1_000,
    );
    assert_eq!(res_new_escrow, Err(Ok(EscrowError::TokenNotWhitelisted)));

    // Existing open escrow is NOT bricked: release_to_anchor succeeds completely!
    let res_release = client.try_release_to_anchor(&escrow_id, &payer, &anchor_addr);
    assert!(res_release.is_ok());

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disbursed);
    assert_eq!(token_client.balance(&anchor_addr), 19_600);
    assert_eq!(token_client.balance(&treasury), 400);
}

// ==============================================================================
// RATE-LIMITING VOLUME GOVERNOR TESTS (Issue #57)
// ==============================================================================

#[test]
fn test_set_and_get_token_volume_limit() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, _, _, token_client, _) = setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200);

    // Initial limit should be 0 (unlimited/disabled)
    assert_eq!(client.get_token_volume_limit(&token_client.address), 0);
    assert_eq!(client.get_volume_limit(&token_client.address), 0);

    // Admin sets limit
    let res = client.try_set_token_volume_limit(&admin, &token_client.address, &50_000);
    assert!(res.is_ok());
    assert_eq!(client.get_token_volume_limit(&token_client.address), 50_000);
    assert_eq!(client.get_volume_limit(&token_client.address), 50_000);

    // Alias set_volume_limit works
    let res_alias = client.try_set_volume_limit(&admin, &token_client.address, &75_000);
    assert!(res_alias.is_ok());
    assert_eq!(client.get_token_volume_limit(&token_client.address), 75_000);

    // Non-admin cannot set limit
    let res_unauth = client.try_set_token_volume_limit(&payer, &token_client.address, &100_000);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));

    // Setting negative limit is rejected
    let res_neg = client.try_set_token_volume_limit(&admin, &token_client.address, &-100);
    assert_eq!(res_neg, Err(Ok(EscrowError::InvalidVolumeLimit)));

    // Admin disables limit by setting to 0
    let res_zero = client.try_set_token_volume_limit(&admin, &token_client.address, &0);
    assert!(res_zero.is_ok());
    assert_eq!(client.get_token_volume_limit(&token_client.address), 0);
}

#[test]
fn test_hourly_volume_tracking_single_and_multiple_escrows() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _token_admin) =
        setup_test_env(&env, 500_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 1_000);

    // Initial volume should be 0
    assert_eq!(client.get_token_hourly_volume(&token_client.address), 0);
    assert_eq!(client.get_hourly_volume(&token_client.address), 0);

    // Create first escrow with 10,000
    let profile_hash = BytesN::from_array(&env, &[1u8; 32]);
    client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        10_000
    );

    // Create second escrow with 25,000 at timestamp 1,500
    env.ledger().with_mut(|l| l.timestamp = 1_500);
    client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &25_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        35_000
    );

    // Check volume tracker struct
    let tracker = client.get_token_volume_tracker(&token_client.address);
    assert_eq!(tracker.window_start, 1_000);
    assert_eq!(tracker.volume, 35_000);

    // Setup second token and verify independent volume tracking
    let token2_admin = Address::generate(&env);
    let token2_contract = env.register_stellar_asset_contract_v2(token2_admin);
    let token2_client = TokenClient::new(&env, &token2_contract.address());
    let token2_admin_client = StellarAssetClient::new(&env, &token2_contract.address());
    token2_admin_client.mint(&payer, &100_000);

    client.create_escrow(
        &payer,
        &beneficiary,
        &token2_client.address,
        &7_500,
        &profile_hash,
        &500,
    );

    // Token 2 volume is 7,500 while Token 1 remains 35,000
    assert_eq!(
        client.get_token_hourly_volume(&token2_client.address),
        7_500
    );
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        35_000
    );
}

#[test]
fn test_revert_create_escrow_when_hourly_volume_limit_exceeded() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 2_000);

    // Set hourly volume limit to 30,000
    client.set_token_volume_limit(&admin, &token_client.address, &30_000);

    let profile_hash = BytesN::from_array(&env, &[2u8; 32]);

    // Create escrow with 20,000 -> succeeds
    let id1 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &20_000,
        &profile_hash,
        &500,
    );
    assert_eq!(id1, 1);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        20_000
    );

    // Attempting 15,000 exceeds 30,000 (20,000 + 15,000 = 35,000 > 30,000) -> Reverts!
    let res_exceed = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &15_000,
        &profile_hash,
        &500,
    );
    assert_eq!(res_exceed, Err(Ok(EscrowError::HourlyVolumeLimitExceeded)));

    // Verify payer balance untouched and counter not incremented
    assert_eq!(token_client.balance(&payer), 80_000);
    assert_eq!(client.get_counter(), 1);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        20_000
    );

    // Deposit exactly 10,000 -> reaches 30,000 cap exactly -> succeeds!
    let id2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );
    assert_eq!(id2, 2);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        30_000
    );

    // Any further deposit (even 1 token) in this hour is rejected
    let res_one = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &1,
        &profile_hash,
        &500,
    );
    assert_eq!(res_one, Err(Ok(EscrowError::HourlyVolumeLimitExceeded)));
}

#[test]
fn test_rolling_window_expiration_resets_volume_limit() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 200_000);
    client.init(&admin, &treasury, &200);

    // Set starting timestamp to 10,000
    env.ledger().with_mut(|l| l.timestamp = 10_000);

    // Set limit to 25,000
    client.set_token_volume_limit(&admin, &token_client.address, &25_000);

    let profile_hash = BytesN::from_array(&env, &[3u8; 32]);

    // Fill entire limit
    client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &25_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        25_000
    );

    // Immediate deposit is rejected
    let res_blocked = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &500,
    );
    assert_eq!(res_blocked, Err(Ok(EscrowError::HourlyVolumeLimitExceeded)));

    // Advance timestamp by 3,599 seconds (t = 13,599). 1 hour has NOT elapsed yet (< 3600s)
    env.ledger().with_mut(|l| l.timestamp = 13_599);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        25_000
    );

    let res_still_blocked = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        res_still_blocked,
        Err(Ok(EscrowError::HourlyVolumeLimitExceeded))
    );

    // Advance timestamp by 1 more second to 13,600 (exactly 3,600 seconds elapsed)
    env.ledger().with_mut(|l| l.timestamp = 13_600);

    // Query shows hourly volume reset to 0
    assert_eq!(client.get_token_hourly_volume(&token_client.address), 0);

    // Now a new deposit of 15,000 succeeds!
    let id_new = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &15_000,
        &profile_hash,
        &500,
    );
    assert_eq!(id_new, 2);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        15_000
    );

    let tracker = client.get_token_volume_tracker(&token_client.address);
    assert_eq!(tracker.window_start, 13_600);
    assert_eq!(tracker.volume, 15_000);
}

#[test]
fn test_institutional_anchor_administrative_bypass() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, token_admin) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 5_000);

    // Set hourly volume limit to 10,000
    client.set_token_volume_limit(&admin, &token_client.address, &10_000);

    let profile_hash = BytesN::from_array(&env, &[4u8; 32]);

    // Regular user fills the limit to 10,000
    client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Regular user is now blocked
    let res_blocked = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile_hash,
        &500,
    );
    assert_eq!(res_blocked, Err(Ok(EscrowError::HourlyVolumeLimitExceeded)));

    // anchor_addr is initially not verified
    assert!(!client.is_institutional_anchor(&anchor_addr));
    assert!(!client.is_anchor_bypass(&anchor_addr));

    // Admin verifies anchor_addr as an institutional anchor
    let res_set = client.try_set_institutional_anchor(&admin, &anchor_addr, &true);
    assert!(res_set.is_ok());
    assert!(client.is_institutional_anchor(&anchor_addr));
    assert!(client.is_anchor_bypass(&anchor_addr));

    // Mint tokens to anchor_addr
    token_admin.mint(&anchor_addr, &100_000);

    // Institutional anchor creates escrow for 50,000 (far exceeding the 10,000 limit) -> SUCCEEDS!
    let id_anchor = client.create_escrow(
        &anchor_addr,
        &beneficiary,
        &token_client.address,
        &50_000,
        &profile_hash,
        &500,
    );
    assert_eq!(id_anchor, 2);

    // Total hourly inflow accurately reflects the anchor volume
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        60_000
    );

    // Admin revokes anchor bypass
    let res_revoke = client.try_set_anchor_bypass(&admin, &anchor_addr, &false);
    assert!(res_revoke.is_ok());
    assert!(!client.is_institutional_anchor(&anchor_addr));

    // Anchor is now subject to limits and rejected because volume (60k) > limit (10k)
    let res_anchor_rejected = client.try_create_escrow(
        &anchor_addr,
        &beneficiary,
        &token_client.address,
        &1_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        res_anchor_rejected,
        Err(Ok(EscrowError::HourlyVolumeLimitExceeded))
    );

    // Non-admin cannot set institutional anchor
    let res_unauth = client.try_set_institutional_anchor(&payer, &anchor_addr, &true);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_high_transaction_load_simulation() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, token_admin) =
        setup_test_env(&env, 1_000_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 20_000);

    // Hourly limit: 50,000
    client.set_token_volume_limit(&admin, &token_client.address, &50_000);

    let profile_hash = BytesN::from_array(&env, &[5u8; 32]);

    // Simulate 25 consecutive rapid transactions of 2,000 each under high load
    for i in 0..25 {
        let res = client.try_create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &2_000,
            &profile_hash,
            &100,
        );
        assert!(res.is_ok(), "Transaction {} should succeed", i);
    }

    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        50_000
    );
    assert_eq!(client.get_counter(), 25);

    // 26th transaction under high load attempts 1,000 -> Exceeds limit -> Reverted!
    let res_overflow = client.try_create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &1_000,
        &profile_hash,
        &100,
    );
    assert_eq!(
        res_overflow,
        Err(Ok(EscrowError::HourlyVolumeLimitExceeded))
    );

    // Institutional anchor sends a high-volume batch through bypass
    client.set_institutional_anchor(&admin, &anchor_addr, &true);
    token_admin.mint(&anchor_addr, &200_000);

    let res_anchor = client.try_create_escrow(
        &anchor_addr,
        &beneficiary,
        &token_client.address,
        &150_000,
        &profile_hash,
        &100,
    );
    assert!(res_anchor.is_ok());
    assert_eq!(client.get_counter(), 26);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        200_000
    );

    // Advance 1 hour into the future (3600s)
    env.ledger().with_mut(|l| l.timestamp = 23_600);

    // High transaction load resumes in the new hour window
    for i in 0..25 {
        let res = client.try_create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &2_000,
            &profile_hash,
            &100,
        );
        assert!(
            res.is_ok(),
            "Second-window transaction {} should succeed",
            i
        );
    }
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        50_000
    );
    assert_eq!(client.get_counter(), 51);
}

#[test]
fn test_admin_reset_token_volume_tracker() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|l| l.timestamp = 50_000);
    client.set_token_volume_limit(&admin, &token_client.address, &20_000);

    let profile_hash = BytesN::from_array(&env, &[6u8; 32]);
    client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &20_000,
        &profile_hash,
        &500,
    );
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        20_000
    );

    // Next deposit blocked
    assert_eq!(
        client.try_create_escrow(
            &payer,
            &beneficiary,
            &token_client.address,
            &1_000,
            &profile_hash,
            &500
        ),
        Err(Ok(EscrowError::HourlyVolumeLimitExceeded))
    );

    // Non-admin reset fails
    let res_unauth = client.try_reset_token_volume_tracker(&payer, &token_client.address);
    assert_eq!(res_unauth, Err(Ok(EscrowError::Unauthorized)));

    // Admin resets volume tracker manually
    let res_reset = client.try_reset_token_volume_tracker(&admin, &token_client.address);
    assert!(res_reset.is_ok());
    assert_eq!(client.get_token_hourly_volume(&token_client.address), 0);

    // Payer can immediately deposit again without waiting 1 hour
    let id_new = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );
    assert_eq!(id_new, 2);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        10_000
    );
}

#[test]
fn test_volume_governor_uninitialized_and_disabled_modes() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, _, _, _, anchor_addr, token_client, _) = setup_test_env(&env, 50_000);

    // Uninitialized calls fail with NotInitialized
    let res_set = client.try_set_token_volume_limit(&admin, &token_client.address, &10_000);
    assert_eq!(res_set, Err(Ok(EscrowError::NotInitialized)));

    let res_anchor = client.try_set_institutional_anchor(&admin, &anchor_addr, &true);
    assert_eq!(res_anchor, Err(Ok(EscrowError::NotInitialized)));

    let res_reset = client.try_reset_token_volume_tracker(&admin, &token_client.address);
    assert_eq!(res_reset, Err(Ok(EscrowError::NotInitialized)));
}

#[test]
fn test_time_weighted_cancellation_uses_single_floor_and_routes_funds() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    env.ledger().with_mut(|ledger| ledger.timestamp = 1_000);

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10,
        profile_hash: BytesN::from_array(&env, &[31; 32]),
        lock_duration: 11,
        cancellation_penalty_bps: 1_100,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);
    env.ledger().with_mut(|ledger| ledger.timestamp = 1_010);

    client.cancel_escrow(&escrow_id, &payer);

    // Flooring the full ratio gives 1; flooring the intermediate fee would incorrectly give 0.
    assert_eq!(10 * 1_100 * 10 / (10_000 * 11), 1);
    assert_eq!(token_client.balance(&beneficiary), 1);
    assert_eq!(token_client.balance(&payer), 19_999);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Refunded);
}

#[test]
fn test_cancellation_rejects_deadline_and_bps_above_full_penalty() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let mut params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 1_000,
        profile_hash: BytesN::from_array(&env, &[32; 32]),
        lock_duration: 10,
        cancellation_penalty_bps: 10_001,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    };
    assert_eq!(
        client.try_create_escrow_with_params(&params),
        Err(Ok(EscrowError::InvalidBps))
    );

    params.cancellation_penalty_bps = 10_000;
    let escrow_id = client.create_escrow_with_params(&params);
    env.ledger().with_mut(|ledger| ledger.timestamp += 10);
    assert_eq!(
        client.try_cancel_escrow(&escrow_id, &payer),
        Err(Ok(EscrowError::UnlockTimePassed))
    );
}

#[test]
fn test_referrer_receives_twenty_percent_of_platform_fee() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 20_000);
    let referrer = Address::generate(&env);
    client.init(&admin, &treasury, &200);
    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[33; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: Some(referrer.clone()),
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);

    client.release_to_anchor(&escrow_id, &payer, &anchor);

    assert_eq!(token_client.balance(&treasury), 160);
    assert_eq!(token_client.balance(&referrer), 40);
    assert_eq!(token_client.balance(&anchor), 9_800);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_stream_accrues_per_second_and_caps_withdrawal_at_end() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100);
    client.init(&admin, &treasury, &0);
    env.ledger().with_mut(|ledger| ledger.timestamp = 1_000);
    let stream_id = client.create_stream(&payer, &beneficiary, &token_client.address, &3, &10);

    env.ledger().with_mut(|ledger| ledger.timestamp = 1_001);
    assert_eq!(client.stream_withdraw(&stream_id, &beneficiary), 3);
    assert_eq!(client.stream_withdraw(&stream_id, &beneficiary), 0);
    env.ledger().with_mut(|ledger| ledger.timestamp = 1_002);
    assert_eq!(client.stream_withdraw(&stream_id, &beneficiary), 3);
    env.ledger().with_mut(|ledger| ledger.timestamp = 1_012);
    assert_eq!(client.stream_withdraw(&stream_id, &beneficiary), 24);

    assert_eq!(token_client.balance(&beneficiary), 30);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_terminating_stream_returns_only_unaccrued_capital() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100);
    client.init(&admin, &treasury, &0);
    env.ledger().with_mut(|ledger| ledger.timestamp = 2_000);
    let stream_id = client.create_stream(&payer, &beneficiary, &token_client.address, &2, &10);
    env.ledger().with_mut(|ledger| ledger.timestamp = 2_004);

    assert_eq!(client.terminate_stream(&stream_id, &payer), 12);
    assert_eq!(client.stream_withdraw(&stream_id, &beneficiary), 8);
    assert_eq!(token_client.balance(&payer), 92);
    assert_eq!(token_client.balance(&beneficiary), 8);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(
        client.try_terminate_stream(&stream_id, &payer),
        Err(Ok(EscrowError::StreamTerminated))
    );
}

// -------------------------------------------------------------------------------------------------
// Partial Dispute Settlement with Mutual Consent Tests (Issue #58)
// -------------------------------------------------------------------------------------------------

#[test]
fn test_propose_settlement_success() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[15u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Payer proposes 40% (4_000 bps) to payer, leaving 60% (6_000 bps) to beneficiary
    let res = client.try_propose_settlement(&escrow_id, &4_000);
    assert!(res.is_ok());

    let proposal = client.get_settlement_proposal(&escrow_id);
    assert_eq!(proposal.escrow_id, escrow_id);
    assert_eq!(proposal.proposer, payer);
    assert_eq!(proposal.payer_bps, 4_000);
}

#[test]
fn test_accept_settlement_success_disburses_funds() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[16u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Payer proposes 3_500 bps (35% to payer, 65% to beneficiary)
    assert!(client.try_propose_settlement(&escrow_id, &3_500).is_ok());

    // Beneficiary accepts settlement proposal
    let res_accept = client.try_accept_settlement(&escrow_id);
    assert!(res_accept.is_ok());

    // Funds disbursed immediately: payer gets 3,500, beneficiary gets 6,500
    assert_eq!(token_client.balance(&payer), 3_500);
    assert_eq!(token_client.balance(&beneficiary), 6_500);
    assert_eq!(token_client.balance(&contract_id), 0);

    // Escrow marked Disbursed
    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disbursed);

    // Settlement proposal removed
    assert_eq!(
        client.try_get_settlement_proposal(&escrow_id),
        Err(Ok(EscrowError::ProposalNotFound))
    );

    // Attempting to accept again fails with InvalidStatus
    assert_eq!(
        client.try_accept_settlement(&escrow_id),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_oracle_deviation_disputes_escrow_and_admin_can_resolve_once() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    let oracle = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle, 110);
    client.configure_rate_oracle(&admin, &oracle, &1_000);

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[34; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: Some(100),
        hashlock: None,
        secondary_beneficiary: None,
    };
    let within_limit_id = client.create_escrow_with_params(&params);
    client.release_to_anchor(&within_limit_id, &payer, &anchor);
    assert_eq!(
        client.get_escrow(&within_limit_id).status,
        EscrowStatus::Disbursed
    );

    set_mock_rate(&env, &oracle, 111);
    let disputed_id = client.create_escrow_with_params(&params);
    client.release_to_anchor(&disputed_id, &payer, &anchor);
    assert_eq!(
        client.get_escrow(&disputed_id).status,
        EscrowStatus::Disputed
    );
    assert_eq!(token_client.balance(&contract_id), 10_000);

    client.resolve_dispute(&disputed_id, &admin, &5_000, &5_000);
    assert_eq!(token_client.balance(&payer), 5_000);
    assert_eq!(token_client.balance(&beneficiary), 5_000);
    assert_eq!(
        client.try_resolve_dispute(&disputed_id, &admin, &5_000, &5_000),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_split_release_pays_referrer_from_fee_only() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    let recipient = Address::generate(&env);
    let referrer = Address::generate(&env);
    client.init(&admin, &treasury, &200);
    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[35; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: Some(referrer.clone()),
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);
    let commitments = vec![
        &env,
        DisbursementCommitment {
            recipient: recipient.clone(),
            amount: 9_800,
            commitment_hash: BytesN::from_array(&env, &[36; 32]),
        },
    ];

    client.release_split(&escrow_id, &payer, &commitments);

    assert_eq!(token_client.balance(&treasury), 160);
    assert_eq!(token_client.balance(&referrer), 40);
    assert_eq!(token_client.balance(&recipient), 9_800);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_accept_settlement_without_proposal_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[17u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Accept without a proposal must fail with ProposalNotFound
    let res = client.try_accept_settlement(&escrow_id);
    assert_eq!(res, Err(Ok(EscrowError::ProposalNotFound)));
}

#[test]
fn test_propose_settlement_invalid_bps_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[18u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Payer bps > 10_000 rejected
    let res = client.try_propose_settlement(&escrow_id, &10_001);
    assert_eq!(res, Err(Ok(EscrowError::InvalidBps)));
}

#[test]
fn test_propose_settlement_invalid_status_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor_addr, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[19u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Escrow released to anchor -> becomes Disbursed
    client.release_to_anchor(&escrow_id, &payer, &anchor_addr);

    // Propose settlement on already disbursed escrow must fail with InvalidStatus
    let res = client.try_propose_settlement(&escrow_id, &5_000);
    assert_eq!(res, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_propose_settlement_by_unauthorized_party_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let stranger = Address::generate(&env);
    let profile_hash = BytesN::from_array(&env, &[21u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Unrelated party cannot propose a settlement
    let res = client.try_propose_settlement_by(&escrow_id, &stranger, &5_000);
    assert_eq!(res, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_accept_settlement_by_non_counterparty_rejected() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let stranger = Address::generate(&env);
    let profile_hash = BytesN::from_array(&env, &[22u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Payer proposes
    assert!(client.try_propose_settlement(&escrow_id, &5_000).is_ok());

    // Proposer cannot accept their own proposal
    let res_self = client.try_accept_settlement_by(&escrow_id, &payer);
    assert_eq!(res_self, Err(Ok(EscrowError::Unauthorized)));

    // Stranger cannot accept
    let res_stranger = client.try_accept_settlement_by(&escrow_id, &stranger);
    assert_eq!(res_stranger, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn test_edge_case_both_parties_agree_vs_dispute_escalated_to_arbiter() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[23u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // 1. Parties mutually agree to a settlement
    assert!(client.try_propose_settlement(&escrow_id, &7_000).is_ok());
    assert!(client.try_accept_settlement(&escrow_id).is_ok());

    // Status is Disbursed; funds are already settled
    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disbursed);
    assert_eq!(token_client.balance(&payer), 7_000);
    assert_eq!(token_client.balance(&beneficiary), 3_000);

    // 2. An attempt to subsequently escalate to arbiter via resolve_dispute must be rejected
    let res_arbiter = client.try_resolve_dispute(&escrow_id, &admin, &5_000, &5_000);
    assert_eq!(res_arbiter, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_edge_case_arbiter_resolved_first_vs_mutual_settlement() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[24u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // 1. Arbiter resolves dispute first
    let res_arbiter = client.try_resolve_dispute(&escrow_id, &admin, &6_000, &4_000);
    assert!(res_arbiter.is_ok());

    let record = client.get_escrow(&escrow_id);
    assert_eq!(record.status, EscrowStatus::Disputed);

    // 2. Subsequent mutual settlement attempt must be rejected
    let res_prop = client.try_propose_settlement(&escrow_id, &5_000);
    assert_eq!(res_prop, Err(Ok(EscrowError::InvalidStatus)));

    let res_accept = client.try_accept_settlement(&escrow_id);
    assert_eq!(res_accept, Err(Ok(EscrowError::InvalidStatus)));
}

#[test]
fn test_beneficiary_initiated_proposal_success() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let profile_hash = BytesN::from_array(&env, &[25u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &500,
    );

    // Beneficiary initiates proposal offering 2_000 bps to payer, 8_000 bps to beneficiary
    let res_prop = client.try_propose_settlement_by(&escrow_id, &beneficiary, &2_000);
    assert!(res_prop.is_ok());

    let proposal = client.get_settlement_proposal(&escrow_id);
    assert_eq!(proposal.proposer, beneficiary);
    assert_eq!(proposal.payer_bps, 2_000);

    // Payer accepts (as counterparty)
    let res_accept = client.try_accept_settlement_by(&escrow_id, &payer);
    assert!(res_accept.is_ok());

    assert_eq!(token_client.balance(&payer), 2_000);
    assert_eq!(token_client.balance(&beneficiary), 8_000);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_oracle_deviation_also_blocks_split_release() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, recipient, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    let oracle = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle, 111);
    client.configure_rate_oracle(&admin, &oracle, &1_000);
    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[37; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: Some(100),
        hashlock: None,
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);
    let commitments = vec![
        &env,
        DisbursementCommitment {
            recipient: recipient.clone(),
            amount: 10_000,
            commitment_hash: BytesN::from_array(&env, &[38; 32]),
        },
    ];

    client.release_split(&escrow_id, &payer, &commitments);

    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Disputed);
    assert_eq!(token_client.balance(&recipient), 0);
    assert_eq!(token_client.balance(&contract_id), 10_000);
}

// =============================================================================
// Wave Tasks: Issues #67, #65, #64
// =============================================================================

#[contract]
struct MockMaliciousToken;

#[contractimpl]
impl MockMaliciousToken {
    pub fn setup_attack(
        env: Env,
        target_escrow_contract: Address,
        target_escrow_id: u64,
        attacker: Address,
    ) {
        env.storage()
            .instance()
            .set(&symbol_short!("target"), &target_escrow_contract);
        env.storage()
            .instance()
            .set(&symbol_short!("escrow"), &target_escrow_id);
        env.storage()
            .instance()
            .set(&symbol_short!("atk"), &attacker);
        env.storage()
            .instance()
            .set(&symbol_short!("active"), &true);
        env.storage()
            .instance()
            .set(&symbol_short!("caught"), &false);
    }

    pub fn transfer(env: Env, _from: Address, _to: Address, _amount: i128) {
        let is_active: bool = env
            .storage()
            .instance()
            .get(&symbol_short!("active"))
            .unwrap_or(false);
        if is_active {
            env.storage()
                .instance()
                .set(&symbol_short!("active"), &false);
            let target: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("target"))
                .unwrap();
            let escrow_id: u64 = env
                .storage()
                .instance()
                .get(&symbol_short!("escrow"))
                .unwrap();
            let attacker: Address = env.storage().instance().get(&symbol_short!("atk")).unwrap();
            let client = EscrowGateClient::new(&env, &target);
            // Reentrant call back into EscrowGate during transfer execution
            let res = client.try_release_to_anchor(&escrow_id, &attacker, &attacker);
            if res.is_err() {
                env.storage()
                    .instance()
                    .set(&symbol_short!("caught"), &true);
            }
        }
    }

    pub fn balance(_env: Env, _id: Address) -> i128 {
        100_000
    }

    pub fn was_caught(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&symbol_short!("caught"))
            .unwrap_or(false)
    }
}

#[test]
fn test_reentrancy_guard_direct() {
    let env = Env::default();
    let contract_id = env.register(EscrowGate, ());
    env.as_contract(&contract_id, || {
        let guard1 = ReentrancyGuard::enter(&env);
        assert!(guard1.is_ok());
        let guard2 = ReentrancyGuard::enter(&env);
        assert_eq!(guard2.err(), Some(EscrowError::ReentrancyDetected));
        drop(guard1);
        let guard3 = ReentrancyGuard::enter(&env);
        assert!(guard3.is_ok());
    });
}

#[test]
fn test_reentrancy_lock_blocks_recursive_call() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, _, _) =
        setup_test_env(&env, 0);
    client.init(&admin, &treasury, &0);

    let mal_token_id = env.register(MockMaliciousToken, ());
    let mal_token_client = MockMaliciousTokenClient::new(&env, &mal_token_id);
    client.set_token_whitelist(&admin, &mal_token_id, &true);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &mal_token_id,
        &5_000,
        &BytesN::from_array(&env, &[40; 32]),
        &100,
    );

    mal_token_client.setup_attack(&contract_id, &escrow_id, &payer);

    // Call release_to_anchor which invokes transfer() on mal_token, triggering recursive reentrancy
    client.release_to_anchor(&escrow_id, &payer, &beneficiary);

    assert!(mal_token_client.was_caught());
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
}

#[test]
fn test_gas_benchmark_transient_reentrancy_lock_overhead() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &100);

    let mut samples: std::vec::Vec<GasSample> = std::vec::Vec::new();

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[41; 32]),
        &100,
    );
    samples.push(record_gas(
        &env,
        "create_escrow (transient lock)",
        "10k tokens",
    ));

    client.release_to_anchor(&escrow_id, &payer, &anchor);
    samples.push(record_gas(
        &env,
        "release_to_anchor (transient lock)",
        "full release",
    ));

    print_gas_table("Transient storage reentrancy lock overhead", &samples);

    for s in &samples {
        assert!(s.cpu < MAINNET_TX_MAX_CPU_INSTRUCTIONS / 20);
    }
}

#[test]
fn test_htlc_release_with_valid_preimage() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &200);

    let preimage = Bytes::from_slice(&env, b"open-sesame-soroban-htlc-secret");
    let hashlock: BytesN<32> = env.crypto().sha256(&preimage).into();

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[42; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: Some(hashlock.clone()),
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);
    assert_eq!(client.get_hashlock(&escrow_id), hashlock);

    let res = client.try_release_with_preimage(&escrow_id, &preimage);
    assert!(res.is_ok());

    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
    assert_eq!(token_client.balance(&treasury), 200);
    assert_eq!(token_client.balance(&beneficiary), 9_800);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_htlc_release_with_invalid_preimage_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let preimage = Bytes::from_slice(&env, b"correct-secret");
    let hashlock: BytesN<32> = env.crypto().sha256(&preimage).into();

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[43; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: Some(hashlock),
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);

    let wrong_preimage = Bytes::from_slice(&env, b"wrong-guess");
    let res = client.try_release_with_preimage(&escrow_id, &wrong_preimage);
    assert_eq!(res, Err(Ok(EscrowError::InvalidPreimage)));
}

#[test]
fn test_htlc_timeout_refund_functions() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let preimage = Bytes::from_slice(&env, b"unrevealed-secret");
    let hashlock: BytesN<32> = env.crypto().sha256(&preimage).into();

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[44; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: Some(hashlock),
        secondary_beneficiary: None,
    };
    let escrow_id = client.create_escrow_with_params(&params);

    env.ledger().with_mut(|l| l.timestamp += 150);

    assert_eq!(
        client.try_release_with_preimage(&escrow_id, &preimage),
        Err(Ok(EscrowError::UnlockTimePassed))
    );

    let refund_res = client.try_refund(&escrow_id);
    assert!(refund_res.is_ok());
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Refunded);
    assert_eq!(token_client.balance(&payer), 20_000);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_secondary_beneficiary_fallback_payout() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, primary_beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    let secondary = Address::generate(&env);
    client.init(&admin, &treasury, &100);

    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary: primary_beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: BytesN::from_array(&env, &[45; 32]),
        lock_duration: 100,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: Some(secondary.clone()),
    };
    let escrow_id = client.create_escrow_with_params(&params);
    assert_eq!(client.get_secondary_beneficiary(&escrow_id), secondary);

    let res = client.try_redirect_disbursement(&escrow_id, &payer);
    assert!(res.is_ok());

    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
    assert_eq!(token_client.balance(&secondary), 9_900);
    assert_eq!(token_client.balance(&primary_beneficiary), 0);
    assert_eq!(token_client.balance(&treasury), 100);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_secondary_beneficiary_authentication_boundaries() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    let rogue = Address::generate(&env);
    let secondary = Address::generate(&env);
    client.init(&admin, &treasury, &0);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &BytesN::from_array(&env, &[46; 32]),
        &100,
    );

    assert_eq!(
        client.try_set_secondary_beneficiary(&escrow_id, &rogue, &secondary),
        Err(Ok(EscrowError::Unauthorized))
    );

    assert!(client
        .try_set_secondary_beneficiary(&escrow_id, &payer, &secondary)
        .is_ok());
    assert_eq!(client.get_secondary_beneficiary(&escrow_id), secondary);

    assert_eq!(
        client.try_redirect_disbursement(&escrow_id, &rogue),
        Err(Ok(EscrowError::Unauthorized))
    );

    assert!(client.try_redirect_disbursement(&escrow_id, &admin).is_ok());
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
    assert_eq!(token_client.balance(&secondary), 5_000);
}

#[test]
fn test_create_escrow_with_params_rejects_invalid_secondary_beneficiary() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &100);

    let invalid_targets = [contract_id.clone(), payer.clone(), beneficiary.clone()];
    for (idx, invalid_secondary) in invalid_targets.iter().enumerate() {
        let params = EscrowInitParams {
            payer: payer.clone(),
            beneficiary: beneficiary.clone(),
            token: token_client.address.clone(),
            amount: 10_000,
            profile_hash: BytesN::from_array(&env, &[47 + idx as u8; 32]),
            lock_duration: 100,
            cancellation_penalty_bps: 0,
            referrer: None,
            committed_rate: None,
            hashlock: None,
            secondary_beneficiary: Some(invalid_secondary.clone()),
        };
        assert_eq!(
            client.try_create_escrow_with_params(&params),
            Err(Ok(EscrowError::InvalidDisbursementAmount))
        );
    }

    // Rejected calls must not create escrows or move funds.
    assert_eq!(client.get_counter(), 0);
    assert_eq!(token_client.balance(&payer), 20_000);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_set_secondary_beneficiary_rejects_invalid_targets() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &BytesN::from_array(&env, &[51; 32]),
        &100,
    );

    let invalid_targets = [contract_id.clone(), payer.clone(), beneficiary.clone()];
    for invalid_secondary in invalid_targets.iter() {
        assert_eq!(
            client.try_set_secondary_beneficiary(&escrow_id, &payer, invalid_secondary),
            Err(Ok(EscrowError::InvalidDisbursementAmount))
        );
    }
    assert_eq!(
        client.try_get_secondary_beneficiary(&escrow_id),
        Err(Ok(EscrowError::SecondaryBeneficiaryNotFound))
    );

    // A valid fallback target is still accepted and persisted.
    let valid_secondary = Address::generate(&env);
    assert!(client
        .try_set_secondary_beneficiary(&escrow_id, &payer, &valid_secondary)
        .is_ok());
    assert_eq!(
        client.get_secondary_beneficiary(&escrow_id),
        valid_secondary
    );
}

#[test]
fn test_kyc_oracle_trust_and_timestamp_validation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 1_000);
    let rogue = Address::generate(&env);
    client.init(&admin, &treasury, &0);
    env.ledger().with_mut(|l| l.timestamp = 100_000);

    let oracle_pk = BytesN::from_array(&env, &[7u8; 32]);
    let profile_hash = BytesN::from_array(&env, &[8u8; 32]);
    let sig = BytesN::from_array(&env, &[9u8; 64]);

    // Non-admin cannot register KYC oracle
    assert_eq!(
        client.try_register_kyc_oracle(&rogue, &oracle_pk, &true),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Untrusted oracle attestation is rejected
    assert_eq!(
        client.try_verify_kyc_attestation(&payer, &profile_hash, &100_000, &sig, &oracle_pk),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Admin registers trusted oracle
    client.register_kyc_oracle(&admin, &oracle_pk, &true);

    // Future-dated attestation is rejected
    assert_eq!(
        client.try_verify_kyc_attestation(&payer, &profile_hash, &100_001, &sig, &oracle_pk),
        Err(Ok(EscrowError::InvalidKycSignature))
    );

    // Expired (> 24h) attestation is rejected
    assert_eq!(
        client.try_verify_kyc_attestation(&payer, &profile_hash, &10_000, &sig, &oracle_pk),
        Err(Ok(EscrowError::KycAttestationExpired))
    );
}

#[test]
fn test_kyc_attestation_end_to_end() {
    use ed25519_dalek::{Signer, SigningKey};

    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 1_000);
    client.init(&admin, &treasury, &0);

    // Deterministic Ed25519 oracle key pair from a fixed seed.
    let signing_key = SigningKey::from_bytes(&[42u8; 32]);
    let oracle_pubkey_bytes = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
    let profile_hash = BytesN::from_array(&env, &[1u8; 32]);
    let timestamp = 1_700_000_000u64;

    env.ledger().with_mut(|l| l.timestamp = timestamp + 10);

    client.register_kyc_oracle(&admin, &oracle_pubkey_bytes, &true);

    // Contract verifies Ed25519 over profile_hash || attested_at (little-endian u64).
    let mut msg = [0u8; 40];
    msg[..32].copy_from_slice(&profile_hash.to_array());
    msg[32..].copy_from_slice(&timestamp.to_le_bytes());
    let signature = BytesN::from_array(&env, &signing_key.sign(&msg).to_bytes());

    let attestation = client.try_verify_kyc_attestation(
        &payer,
        &profile_hash,
        &timestamp,
        &signature,
        &oracle_pubkey_bytes,
    );
    assert!(
        attestation.is_ok(),
        "try_verify_kyc_attestation should succeed with genuine Ed25519 signature: {:?}",
        attestation.err()
    );

    let stored = client.get_kyc_attestation(&payer);
    assert_eq!(stored.profile_hash, profile_hash);
    assert_eq!(stored.oracle_pubkey, oracle_pubkey_bytes);
    assert_eq!(stored.attested_at, timestamp);

    // A signature over different bytes must be rejected for another user.
    let other_user = Address::generate(&env);
    let mut bad_msg = msg;
    bad_msg[39] ^= 0x01;
    let bad_signature = BytesN::from_array(&env, &signing_key.sign(&bad_msg).to_bytes());
    let tampered_attestation = client.try_verify_kyc_attestation(
        &other_user,
        &profile_hash,
        &timestamp,
        &bad_signature,
        &oracle_pubkey_bytes,
    );
    assert!(
        tampered_attestation.is_err(),
        "try_verify_kyc_attestation should fail with tampered signature"
    );
}

#[test]
fn test_swap_route_authorization_and_isolation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 10_000);
    let rogue = Address::generate(&env);
    let router = Address::generate(&env);
    let token2 = Address::generate(&env);
    client.init(&admin, &treasury, &0);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &BytesN::from_array(&env, &[51u8; 32]),
        &100,
    );

    let route = SwapRoute {
        router,
        token_path: vec![&env, token_client.address.clone(), token2],
        min_return_amount: 4_900,
    };

    // Unauthorized caller cannot hijack swap route
    assert_eq!(
        client.try_declare_swap_route(&rogue, &escrow_id, &route),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Payer sets swap route cleanly without colliding with RateDispute
    client.declare_swap_route(&payer, &escrow_id, &route);
    assert_eq!(client.get_swap_route(&escrow_id), route);

    // Escrow remains unaffected and releasable (no storage corruption)
    env.ledger().with_mut(|l| l.timestamp += 1);
    client.release_to_anchor(&escrow_id, &payer, &anchor);
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
}

#[test]
fn test_anchor_stake_cross_token_drain_and_slash_guards_blocked() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, real_token, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &0);

    // Contract holds real_token from an active escrow
    client.create_escrow(
        &payer,
        &beneficiary,
        &real_token.address,
        &5_000,
        &BytesN::from_array(&env, &[61u8; 32]),
        &1_000,
    );

    // Second token ("fake" or distinct token) minted to anchor
    let fake_admin = Address::generate(&env);
    let fake_contract = env.register_stellar_asset_contract_v2(fake_admin);
    let fake_token = TokenClient::new(&env, &fake_contract.address());
    StellarAssetClient::new(&env, &fake_contract.address()).mint(&anchor, &5_000);

    env.ledger().with_mut(|l| l.timestamp = 1_000);
    client.anchor_stake(&anchor, &fake_token.address, &2_000);
    assert_eq!(client.get_anchor_stake(&anchor).token, fake_token.address);

    // Negative / zero slash rejected; cross-token slash rejected
    assert_eq!(
        client.try_slash_anchor_stake(&admin, &anchor, &0, &fake_token.address, &treasury),
        Err(Ok(EscrowError::ZeroAmount))
    );
    assert_eq!(
        client.try_slash_anchor_stake(&admin, &anchor, &-100, &fake_token.address, &treasury),
        Err(Ok(EscrowError::ZeroAmount))
    );
    assert_eq!(
        client.try_slash_anchor_stake(&admin, &anchor, &500, &real_token.address, &treasury),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Cooldown enforced
    assert_eq!(
        client.try_anchor_unstake(&anchor, &fake_token.address),
        Err(Ok(EscrowError::StakeCooldownNotMet))
    );

    // Advance past 14-day cooldown; attempting to unstake real_token MUST fail!
    env.ledger().with_mut(|l| l.timestamp += 14 * 24 * 3600 + 1);
    assert_eq!(
        client.try_anchor_unstake(&anchor, &real_token.address),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(real_token.balance(&contract_id), 5_000);

    // Unstaking the actual staked token succeeds
    let returned = client.anchor_unstake(&anchor, &fake_token.address);
    assert_eq!(returned, 2_000);
    assert_eq!(fake_token.balance(&anchor), 5_000);
}

// ── Issue #54: Merkle-proof membership for restricted beneficiary whitelists ──

/// Off-chain SHA-256 sorted-pair helper mirroring the contract's internal hashing rule.
fn test_hash_merkle_pair(env: &Env, a: &BytesN<32>, b: &BytesN<32>) -> BytesN<32> {
    let a_arr = a.to_array();
    let b_arr = b.to_array();
    let mut combined = [0u8; 64];
    if a_arr <= b_arr {
        combined[..32].copy_from_slice(&a_arr);
        combined[32..].copy_from_slice(&b_arr);
    } else {
        combined[..32].copy_from_slice(&b_arr);
        combined[32..].copy_from_slice(&a_arr);
    }
    env.crypto()
        .sha256(&Bytes::from_array(env, &combined))
        .into()
}

/// Builds a binary SHA-256 sorted-pair Merkle tree from `leaves` (promoting a lone
/// trailing node at odd levels) and returns `(root, proof)` for `leaf_index`.
fn build_merkle_tree_and_proof(
    env: &Env,
    leaves: &[BytesN<32>],
    leaf_index: usize,
) -> (BytesN<32>, Vec<BytesN<32>>) {
    assert!(!leaves.is_empty(), "Merkle tree requires at least one leaf");
    assert!(leaf_index < leaves.len(), "leaf_index out of bounds");

    let mut level: std::vec::Vec<BytesN<32>> = leaves.to_vec();
    let mut idx = leaf_index;
    let mut proof: Vec<BytesN<32>> = Vec::new(env);

    while level.len() > 1 {
        let mut next_level: std::vec::Vec<BytesN<32>> = std::vec::Vec::new();
        let mut i = 0;
        while i < level.len() {
            if i + 1 < level.len() {
                if i == idx {
                    proof.push_back(level[i + 1].clone());
                } else if i + 1 == idx {
                    proof.push_back(level[i].clone());
                }
                next_level.push(test_hash_merkle_pair(env, &level[i], &level[i + 1]));
                i += 2;
            } else {
                // Odd trailing node promoted directly to the next level.
                next_level.push(level[i].clone());
                i += 1;
            }
        }
        idx /= 2;
        level = next_level;
    }

    (level[0].clone(), proof)
}

#[test]
fn test_merkle_proof_deterministic_sha256_test_vectors() {
    let env = Env::default();
    let (client, _, _, _, _, _, _, _, _) = setup_test_env(&env, 0);

    // Independently computed SHA-256 test vectors for:
    //   L0 = sha256("beneficiary:alice")
    //   L1 = sha256("beneficiary:bob")
    //   L2 = sha256("beneficiary:carol")
    //   L3 = sha256("beneficiary:dave")
    //   H01 = sha256(min(L0, L1) || max(L0, L1))
    //   H23 = sha256(min(L2, L3) || max(L2, L3))
    //   ROOT = sha256(min(H01, H23) || max(H01, H23))  (note H23 < H01)
    let expected_l0 = BytesN::from_array(
        &env,
        &[
            0x77, 0x9b, 0x42, 0xf7, 0x5a, 0x14, 0x7d, 0x8b, 0x9b, 0xef, 0x20, 0xdb, 0xce, 0xcd,
            0x5f, 0x93, 0x47, 0x6b, 0xda, 0xda, 0x9d, 0x93, 0xfc, 0x84, 0xb3, 0x70, 0x92, 0x8b,
            0xf7, 0xf5, 0x7c, 0xc7,
        ],
    );
    let expected_l1 = BytesN::from_array(
        &env,
        &[
            0x7e, 0xeb, 0x28, 0x84, 0x8e, 0x54, 0xdc, 0xe7, 0x16, 0xda, 0xe7, 0xd3, 0x04, 0x60,
            0x93, 0x65, 0xe6, 0x7c, 0x3a, 0x61, 0x69, 0x3a, 0xfa, 0xb8, 0x27, 0x80, 0xab, 0x52,
            0x3d, 0x9f, 0x68, 0x35,
        ],
    );
    let expected_l2 = BytesN::from_array(
        &env,
        &[
            0x06, 0x21, 0x5c, 0xf9, 0x32, 0x80, 0xaa, 0x8e, 0x0a, 0xa0, 0x1d, 0x07, 0x10, 0xf4,
            0x16, 0x6f, 0x98, 0x62, 0x6e, 0xcf, 0x1e, 0xb8, 0x4c, 0xd7, 0x0d, 0x76, 0xe0, 0x0d,
            0x3d, 0x03, 0x8b, 0x2e,
        ],
    );
    let expected_l3 = BytesN::from_array(
        &env,
        &[
            0x8e, 0x7d, 0xe2, 0x07, 0x32, 0x64, 0x32, 0xc1, 0x56, 0x1a, 0x60, 0x99, 0x5a, 0x2d,
            0x85, 0x59, 0x07, 0x4f, 0xc3, 0xad, 0xe2, 0xd4, 0xad, 0xd2, 0x1d, 0x9a, 0x76, 0xc0,
            0x39, 0xe4, 0x51, 0xcc,
        ],
    );
    let expected_h01 = BytesN::from_array(
        &env,
        &[
            0xf8, 0x7b, 0x22, 0x3f, 0x59, 0x52, 0x6d, 0x83, 0x0c, 0x44, 0xe6, 0x4f, 0x04, 0x61,
            0x1e, 0x29, 0x9e, 0x51, 0x68, 0x7f, 0x80, 0x33, 0x4d, 0x04, 0x30, 0x46, 0x92, 0xf6,
            0x83, 0x93, 0xee, 0x7c,
        ],
    );
    let expected_h23 = BytesN::from_array(
        &env,
        &[
            0x87, 0x07, 0x00, 0xd8, 0x97, 0x89, 0xd2, 0xa6, 0x3b, 0x67, 0xf3, 0xb6, 0xf0, 0xe0,
            0x57, 0x33, 0x02, 0xbd, 0xe7, 0xbb, 0x15, 0x58, 0x50, 0x84, 0x58, 0xf3, 0x6f, 0x59,
            0x39, 0x26, 0x1c, 0x4c,
        ],
    );
    let expected_root = BytesN::from_array(
        &env,
        &[
            0x93, 0x86, 0xb2, 0x5c, 0x97, 0x83, 0x8b, 0xab, 0x65, 0x0b, 0x50, 0x07, 0x7a, 0xb5,
            0x2f, 0x2f, 0xaa, 0x58, 0x40, 0xda, 0x37, 0x48, 0xc9, 0x4c, 0xd6, 0xd1, 0xbe, 0xed,
            0xfc, 0x3b, 0xad, 0x31,
        ],
    );
    let expected_root3 = BytesN::from_array(
        &env,
        &[
            0xd6, 0x3f, 0x22, 0x65, 0x79, 0x0b, 0x92, 0x3b, 0x71, 0x88, 0x6a, 0x42, 0xef, 0x65,
            0xd9, 0xde, 0x34, 0xcd, 0x68, 0xd1, 0x8e, 0xb1, 0x7f, 0x45, 0xe3, 0xb3, 0xef, 0xda,
            0x24, 0x32, 0x56, 0xe4,
        ],
    );

    // Confirm raw SHA-256 leaf generation matches the external test vectors.
    let l0: BytesN<32> = env
        .crypto()
        .sha256(&Bytes::from_slice(&env, b"beneficiary:alice"))
        .into();
    let l1: BytesN<32> = env
        .crypto()
        .sha256(&Bytes::from_slice(&env, b"beneficiary:bob"))
        .into();
    let l2: BytesN<32> = env
        .crypto()
        .sha256(&Bytes::from_slice(&env, b"beneficiary:carol"))
        .into();
    let l3: BytesN<32> = env
        .crypto()
        .sha256(&Bytes::from_slice(&env, b"beneficiary:dave"))
        .into();
    assert_eq!(l0, expected_l0);
    assert_eq!(l1, expected_l1);
    assert_eq!(l2, expected_l2);
    assert_eq!(l3, expected_l3);

    // Verify 4-leaf balanced tree root and every leaf's proof.
    let leaves4 = [l0.clone(), l1.clone(), l2.clone(), l3.clone()];
    for (i, leaf) in leaves4.iter().enumerate() {
        let (root, proof) = build_merkle_tree_and_proof(&env, &leaves4, i);
        assert_eq!(root, expected_root);
        assert!(client.verify_merkle_proof(leaf, &proof, &expected_root));
    }

    // Verify explicit hardcoded sibling proofs directly against the contract.
    assert!(client.verify_merkle_proof(
        &expected_l0,
        &vec![&env, expected_l1.clone(), expected_h23.clone()],
        &expected_root,
    ));
    assert!(client.verify_merkle_proof(
        &expected_l3,
        &vec![&env, expected_l2.clone(), expected_h01.clone()],
        &expected_root,
    ));

    // Verify 3-leaf odd tree vector (L2 promoted without sibling at level 0).
    let leaves3 = [l0.clone(), l1.clone(), l2.clone()];
    for (i, leaf) in leaves3.iter().enumerate() {
        let (root3, proof3) = build_merkle_tree_and_proof(&env, &leaves3, i);
        assert_eq!(root3, expected_root3);
        assert!(client.verify_merkle_proof(leaf, &proof3, &expected_root3));
    }
    assert!(client.verify_merkle_proof(&expected_l2, &vec![&env, expected_h01], &expected_root3,));
}

#[test]
fn test_verify_merkle_proof_edge_cases_and_tampering() {
    let env = Env::default();
    let (client, _, _, _, _, _, _, _, _) = setup_test_env(&env, 0);

    // Single-leaf tree: root == leaf with empty proof.
    let single_leaf = BytesN::from_array(&env, &[0x42u8; 32]);
    let other_leaf = BytesN::from_array(&env, &[0x43u8; 32]);
    let empty_proof: Vec<BytesN<32>> = Vec::new(&env);
    assert!(client.verify_merkle_proof(&single_leaf, &empty_proof, &single_leaf));
    assert!(!client.verify_merkle_proof(&other_leaf, &empty_proof, &single_leaf));

    // Odd & even tree sizes: 2, 3, 5, 7, 8 leaves.
    for size in [2usize, 3, 5, 7, 8] {
        let mut leaves = std::vec::Vec::new();
        for i in 0..size {
            let mut seed = [0u8; 32];
            seed[0] = size as u8;
            seed[31] = i as u8;
            leaves.push(env.crypto().sha256(&Bytes::from_array(&env, &seed)).into());
        }
        for (i, leaf) in leaves.iter().enumerate() {
            let (root, proof) = build_merkle_tree_and_proof(&env, &leaves, i);
            assert!(client.verify_merkle_proof(leaf, &proof, &root));
        }
    }

    // Build an 8-leaf tree to test tampering scenarios.
    let leaves: std::vec::Vec<BytesN<32>> = (0u8..8)
        .map(|i| {
            env.crypto()
                .sha256(&Bytes::from_array(&env, &[i; 32]))
                .into()
        })
        .collect();
    let (root, valid_proof) = build_merkle_tree_and_proof(&env, &leaves, 2);
    assert!(client.verify_merkle_proof(&leaves[2], &valid_proof, &root));

    // 1. Wrong leaf with valid proof.
    assert!(!client.verify_merkle_proof(&leaves[3], &valid_proof, &root));

    // 2. Single-bit flip in leaf.
    let mut bad_leaf_arr = leaves[2].to_array();
    bad_leaf_arr[0] ^= 0x01;
    assert!(!client.verify_merkle_proof(
        &BytesN::from_array(&env, &bad_leaf_arr),
        &valid_proof,
        &root
    ));

    // 3. Single-bit flip in proof sibling.
    let mut bad_sibling_arr = valid_proof.get(0).unwrap().to_array();
    bad_sibling_arr[15] ^= 0x80;
    let mut tampered_proof = valid_proof.clone();
    tampered_proof.set(0, BytesN::from_array(&env, &bad_sibling_arr));
    assert!(!client.verify_merkle_proof(&leaves[2], &tampered_proof, &root));

    // 4. Single-bit flip in root.
    let mut bad_root_arr = root.to_array();
    bad_root_arr[31] ^= 0x01;
    assert!(!client.verify_merkle_proof(
        &leaves[2],
        &valid_proof,
        &BytesN::from_array(&env, &bad_root_arr)
    ));

    // 5. Reversed proof order fails for multi-level trees.
    let reversed_proof = vec![
        &env,
        valid_proof.get(2).unwrap(),
        valid_proof.get(1).unwrap(),
        valid_proof.get(0).unwrap(),
    ];
    assert!(!client.verify_merkle_proof(&leaves[2], &reversed_proof, &root));

    // 6. Truncated proof fails.
    let truncated_proof = vec![
        &env,
        valid_proof.get(0).unwrap(),
        valid_proof.get(1).unwrap(),
    ];
    assert!(!client.verify_merkle_proof(&leaves[2], &truncated_proof, &root));

    // 7. Extra trailing sibling fails.
    let mut extended_proof = valid_proof.clone();
    extended_proof.push_back(BytesN::from_array(&env, &[0xaa; 32]));
    assert!(!client.verify_merkle_proof(&leaves[2], &extended_proof, &root));

    // 8. Proof at exact MAX_MERKLE_PROOF_DEPTH (32) succeeds when matching root,
    //    while MAX_MERKLE_PROOF_DEPTH + 1 (33) is rejected.
    let depth_leaf = BytesN::from_array(&env, &[0x11u8; 32]);
    let mut max_proof: Vec<BytesN<32>> = Vec::new(&env);
    let mut computed = depth_leaf.clone();
    for step in 0..MAX_MERKLE_PROOF_DEPTH {
        let sibling = BytesN::from_array(&env, &[step as u8; 32]);
        computed = test_hash_merkle_pair(&env, &computed, &sibling);
        max_proof.push_back(sibling);
    }
    assert!(client.verify_merkle_proof(&depth_leaf, &max_proof, &computed));

    let extra_sibling = BytesN::from_array(&env, &[0xffu8; 32]);
    let too_deep_root = test_hash_merkle_pair(&env, &computed, &extra_sibling);
    let mut too_deep_proof = max_proof.clone();
    too_deep_proof.push_back(extra_sibling);
    assert!(!client.verify_merkle_proof(&depth_leaf, &too_deep_proof, &too_deep_root));
}

#[test]
fn test_merkle_root_storage_and_admin_authorization() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, _, _, _, token_client, _) = setup_test_env(&env, 0);
    let rogue = Address::generate(&env);
    let admin2 = Address::generate(&env);
    let root_a = BytesN::from_array(&env, &[0xau8; 32]);
    let root_b = BytesN::from_array(&env, &[0xbu8; 32]);

    // Pre-init calls rejected.
    assert_eq!(
        client.try_set_merkle_root(&admin, &root_a),
        Err(Ok(EscrowError::NotInitialized))
    );
    assert_eq!(
        client.try_clear_merkle_root(&admin),
        Err(Ok(EscrowError::NotInitialized))
    );
    assert_eq!(
        client.try_set_corridor_merkle_root(&admin, &token_client.address, &root_a),
        Err(Ok(EscrowError::NotInitialized))
    );
    assert_eq!(
        client.try_clear_corridor_merkle_root(&admin, &token_client.address),
        Err(Ok(EscrowError::NotInitialized))
    );

    client.init(&admin, &treasury, &100);
    client.add_admin(&admin, &admin2);

    // Defaults: no root set and corridor unrestricted.
    assert_eq!(client.get_merkle_root(), None);
    assert_eq!(client.get_corridor_merkle_root(&token_client.address), None);
    assert!(!client.is_corridor_restricted(&token_client.address));

    // Non-admin cannot set or clear roots.
    assert_eq!(
        client.try_set_merkle_root(&rogue, &root_a),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_clear_merkle_root(&rogue),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_set_corridor_merkle_root(&rogue, &token_client.address, &root_a),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_clear_corridor_merkle_root(&rogue, &token_client.address),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Primary admin sets global root; verify instance storage entry.
    client.set_merkle_root(&admin, &root_a);
    assert_eq!(client.get_merkle_root(), Some(root_a.clone()));
    assert!(client.is_corridor_restricted(&token_client.address));
    env.as_contract(&contract_id, || {
        let stored: Option<BytesN<32>> = env
            .storage()
            .instance()
            .get(&DataKey::BeneficiaryMerkleRoot);
        assert_eq!(stored, Some(root_a.clone()));
    });

    // Secondary admin sets corridor root; verify instance storage entry.
    client.set_corridor_merkle_root(&admin2, &token_client.address, &root_b);
    assert_eq!(
        client.get_corridor_merkle_root(&token_client.address),
        Some(root_b.clone())
    );
    env.as_contract(&contract_id, || {
        let stored: Option<BytesN<32>> = env
            .storage()
            .instance()
            .get(&DataKey::CorridorMerkleRoot(token_client.address.clone()));
        assert_eq!(stored, Some(root_b.clone()));
    });

    // Clear both roots and verify state returns to unrestricted.
    client.clear_corridor_merkle_root(&admin, &token_client.address);
    assert_eq!(client.get_corridor_merkle_root(&token_client.address), None);
    assert!(client.is_corridor_restricted(&token_client.address)); // global still set

    client.clear_merkle_root(&admin2);
    assert_eq!(client.get_merkle_root(), None);
    assert!(!client.is_corridor_restricted(&token_client.address));
}

#[test]
fn test_create_escrow_restricted_corridor_merkle_enforcement() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, _, token_a, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &100);

    // Second unrestricted token corridor.
    let token_b_admin = Address::generate(&env);
    let token_b_contract = env.register_stellar_asset_contract_v2(token_b_admin);
    let token_b = TokenClient::new(&env, &token_b_contract.address());
    StellarAssetClient::new(&env, &token_b_contract.address()).mint(&payer, &50_000);

    // Generate 4 whitelisted beneficiaries and 1 non-whitelisted beneficiary.
    let b0 = Address::generate(&env);
    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);
    let outsider = Address::generate(&env);

    let leaves = [
        client.compute_beneficiary_leaf(&b0),
        client.compute_beneficiary_leaf(&b1),
        client.compute_beneficiary_leaf(&b2),
        client.compute_beneficiary_leaf(&b3),
    ];
    let (corridor_root, proof_b0) = build_merkle_tree_and_proof(&env, &leaves, 0);
    let (_, proof_b1) = build_merkle_tree_and_proof(&env, &leaves, 1);
    let (_, proof_b2) = build_merkle_tree_and_proof(&env, &leaves, 2);
    let (_, proof_b3) = build_merkle_tree_and_proof(&env, &leaves, 3);

    // Restrict token_a corridor while keeping token_b unrestricted.
    client.set_corridor_merkle_root(&admin, &token_a.address, &corridor_root);
    assert!(client.is_corridor_restricted(&token_a.address));
    assert!(!client.is_corridor_restricted(&token_b.address));

    let profile = BytesN::from_array(&env, &[0x54; 32]);

    // Legacy create_escrow without proof MUST fail on restricted corridor without side effects.
    assert_eq!(
        client.try_create_escrow(&payer, &b0, &token_a.address, &1_000, &profile, &600),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(client.get_counter(), 0);
    assert_eq!(token_a.balance(&payer), 50_000);
    assert_eq!(token_a.balance(&contract_id), 0);
    assert_eq!(client.get_token_hourly_volume(&token_a.address), 0);

    // create_escrow_with_params without proof MUST also fail on restricted corridor.
    let params = EscrowInitParams {
        payer: payer.clone(),
        beneficiary: b0.clone(),
        token: token_a.address.clone(),
        amount: 1_000,
        profile_hash: profile.clone(),
        lock_duration: 600,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    };
    assert_eq!(
        client.try_create_escrow_with_params(&params),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Unrestricted corridor token_b still allows legacy create_escrow for any beneficiary.
    let unrestricted_id =
        client.create_escrow(&payer, &outsider, &token_b.address, &1_000, &profile, &600);
    assert_eq!(unrestricted_id, 1);

    // Non-whitelisted outsider rejected even when presenting a valid proof for b0.
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &outsider,
            &token_a.address,
            &1_000,
            &profile,
            &600,
            &proof_b0,
        ),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Whitelisted b0 rejected when presenting b1's proof or an empty proof.
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &b0,
            &token_a.address,
            &1_000,
            &profile,
            &600,
            &proof_b1,
        ),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &b0,
            &token_a.address,
            &1_000,
            &profile,
            &600,
            &Vec::new(&env),
        ),
        Err(Ok(EscrowError::Unauthorized))
    );

    // View helper accurately reflects membership.
    assert!(client.verify_beneficiary_membership(&token_a.address, &b0, &proof_b0));
    assert!(!client.verify_beneficiary_membership(&token_a.address, &outsider, &proof_b0));
    assert!(client.verify_beneficiary_membership(&token_b.address, &outsider, &Vec::new(&env)));

    // All 4 whitelisted beneficiaries succeed with their matching Merkle proofs.
    for (beneficiary, proof) in [
        (&b0, &proof_b0),
        (&b1, &proof_b1),
        (&b2, &proof_b2),
        (&b3, &proof_b3),
    ] {
        let escrow_id = client.create_escrow_with_proof(
            &payer,
            beneficiary,
            &token_a.address,
            &2_000,
            &profile,
            &600,
            proof,
        );
        let record = client.get_escrow(&escrow_id);
        assert_eq!(record.beneficiary, *beneficiary);
        assert_eq!(record.amount, 2_000);
        assert_eq!(record.status, EscrowStatus::Funded);
    }
    assert_eq!(token_a.balance(&contract_id), 8_000);

    // Clearing the corridor root lifts the restriction for legacy create_escrow.
    client.clear_corridor_merkle_root(&admin, &token_a.address);
    let post_clear_id =
        client.create_escrow(&payer, &outsider, &token_a.address, &1_000, &profile, &600);
    assert_eq!(post_clear_id, 6);
}

#[test]
fn test_global_merkle_root_and_corridor_override() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, token_a, _) = setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &0);

    let token_b_admin = Address::generate(&env);
    let token_b_contract = env.register_stellar_asset_contract_v2(token_b_admin);
    let token_b = TokenClient::new(&env, &token_b_contract.address());
    StellarAssetClient::new(&env, &token_b_contract.address()).mint(&payer, &50_000);

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);
    let b4 = Address::generate(&env);

    let global_leaves = [
        client.compute_beneficiary_leaf(&b1),
        client.compute_beneficiary_leaf(&b2),
    ];
    let (global_root, global_proof_b1) = build_merkle_tree_and_proof(&env, &global_leaves, 0);

    let corridor_leaves = [
        client.compute_beneficiary_leaf(&b3),
        client.compute_beneficiary_leaf(&b4),
    ];
    let (corridor_root, corridor_proof_b3) = build_merkle_tree_and_proof(&env, &corridor_leaves, 0);

    let profile = BytesN::from_array(&env, &[0x77; 32]);

    // Global root applies across both corridors.
    client.set_merkle_root(&admin, &global_root);
    assert!(client
        .try_create_escrow_with_proof(
            &payer,
            &b1,
            &token_a.address,
            &1_000,
            &profile,
            &300,
            &global_proof_b1,
        )
        .is_ok());
    assert!(client
        .try_create_escrow_with_proof(
            &payer,
            &b1,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &global_proof_b1,
        )
        .is_ok());
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &b3,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &corridor_proof_b3,
        ),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Corridor-specific root on token_b overrides global root for token_b only.
    client.set_corridor_merkle_root(&admin, &token_b.address, &corridor_root);
    assert!(client
        .try_create_escrow_with_proof(
            &payer,
            &b3,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &corridor_proof_b3,
        )
        .is_ok());
    // Global member b1 is no longer valid on token_b while corridor override is active.
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &b1,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &global_proof_b1,
        ),
        Err(Ok(EscrowError::Unauthorized))
    );
    // token_a still uses the global root.
    assert!(client
        .try_create_escrow_with_proof(
            &payer,
            &b1,
            &token_a.address,
            &1_000,
            &profile,
            &300,
            &global_proof_b1,
        )
        .is_ok());

    // Clearing corridor override restores fallback to the global root on token_b.
    client.clear_corridor_merkle_root(&admin, &token_b.address);
    assert!(client
        .try_create_escrow_with_proof(
            &payer,
            &b1,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &global_proof_b1,
        )
        .is_ok());
    assert_eq!(
        client.try_create_escrow_with_proof(
            &payer,
            &b3,
            &token_b.address,
            &1_000,
            &profile,
            &300,
            &corridor_proof_b3,
        ),
        Err(Ok(EscrowError::Unauthorized))
    );
}

#[test]
fn test_release_to_anchor_with_proof_and_root_rotation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, anchor, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &200); // 2% fee

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);
    let profile = BytesN::from_array(&env, &[0x88; 32]);

    // Root v1 includes [b1, b2, b3].
    let leaves_v1 = [
        client.compute_beneficiary_leaf(&b1),
        client.compute_beneficiary_leaf(&b2),
        client.compute_beneficiary_leaf(&b3),
    ];
    let (root_v1, proof_v1_b1) = build_merkle_tree_and_proof(&env, &leaves_v1, 0);
    let (_, proof_v1_b2) = build_merkle_tree_and_proof(&env, &leaves_v1, 1);

    client.set_corridor_merkle_root(&admin, &token_client.address, &root_v1);

    // Escrow 1: created & released under Root v1.
    let escrow_1 = client.create_escrow_with_proof(
        &payer,
        &b1,
        &token_client.address,
        &10_000,
        &profile,
        &1_000,
        &proof_v1_b1,
    );
    client.release_to_anchor_with_proof(&escrow_1, &payer, &anchor, &proof_v1_b1);
    assert_eq!(client.get_escrow(&escrow_1).status, EscrowStatus::Disbursed);
    assert_eq!(token_client.balance(&anchor), 9_800);
    assert_eq!(token_client.balance(&treasury), 200);

    // Escrow 2 (b1) and Escrow 3 (b2) created under Root v1.
    let escrow_2 = client.create_escrow_with_proof(
        &payer,
        &b1,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
        &proof_v1_b1,
    );
    let escrow_3 = client.create_escrow_with_proof(
        &payer,
        &b2,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
        &proof_v1_b2,
    );

    // Admin rotates corridor root to Root v2 = [b2, b3] (revoking b1).
    let leaves_v2 = [
        client.compute_beneficiary_leaf(&b2),
        client.compute_beneficiary_leaf(&b3),
    ];
    let (root_v2, proof_v2_b2) = build_merkle_tree_and_proof(&env, &leaves_v2, 0);
    client.set_corridor_merkle_root(&admin, &token_client.address, &root_v2);

    // Release with revoked beneficiary b1's stale proof fails; escrow stays Funded.
    assert_eq!(
        client.try_release_to_anchor_with_proof(&escrow_2, &payer, &anchor, &proof_v1_b1),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(client.get_escrow(&escrow_2).status, EscrowStatus::Funded);

    // Non-existent escrow returns EscrowNotFound.
    assert_eq!(
        client.try_release_to_anchor_with_proof(&999, &payer, &anchor, &proof_v2_b2),
        Err(Ok(EscrowError::EscrowNotFound))
    );

    // Release for still-whitelisted b2 succeeds with updated Root v2 proof.
    client.release_to_anchor_with_proof(&escrow_3, &payer, &anchor, &proof_v2_b2);
    assert_eq!(client.get_escrow(&escrow_3).status, EscrowStatus::Disbursed);
    assert_eq!(token_client.balance(&anchor), 9_800 + 4_900);
    assert_eq!(token_client.balance(&treasury), 200 + 100);
}

// ── Issue #50: Batch escrow creation and settlement ──────────────────────────

fn make_batch_init_param(
    env: &Env,
    payer: &Address,
    beneficiary: &Address,
    token: &Address,
    amount: i128,
    seed: u8,
) -> EscrowInitParams {
    EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token.clone(),
        amount,
        profile_hash: BytesN::from_array(env, &[seed; 32]),
        lock_duration: 3_600,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    }
}

#[test]
fn test_batch_create_escrows_single_cumulative_transfer_and_state() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &100);

    let referrer = Address::generate(&env);
    let fallback = Address::generate(&env);
    let hashlock = BytesN::from_array(&env, &[0x55; 32]);

    let mut items: Vec<EscrowInitParams> = Vec::new(&env);
    let mut beneficiaries = std::vec::Vec::new();
    let amounts = [1_000i128, 2_000, 3_000, 4_000, 5_000];
    for (idx, &amt) in amounts.iter().enumerate() {
        let ben = Address::generate(&env);
        let mut p = make_batch_init_param(
            &env,
            &payer,
            &ben,
            &token_client.address,
            amt,
            (idx + 1) as u8,
        );
        if idx == 0 {
            p.cancellation_penalty_bps = 500;
            p.referrer = Some(referrer.clone());
        }
        if idx == 1 {
            p.hashlock = Some(hashlock.clone());
            p.secondary_beneficiary = Some(fallback.clone());
        }
        beneficiaries.push(ben);
        items.push_back(p);
    }

    let ids = client.batch_create_escrows(&items);

    // Capture events immediately after the invocation before read-only calls reset them.
    // Verify ONLY ONE SAC transfer event occurred for the cumulative sum (15_000).
    let transfer_events = env
        .events()
        .all()
        .iter()
        .filter(|(addr, topics, _)| {
            *addr == token_client.address
                && topics
                    .get(0)
                    .and_then(|t| Symbol::try_from_val(&env, &t).ok())
                    == Some(symbol_short!("transfer"))
        })
        .count();
    assert_eq!(
        transfer_events, 1,
        "expected a single cumulative token transfer for single-payer single-token batch"
    );

    assert_eq!(ids.len(), 5);
    for i in 0..5u32 {
        let escrow_id = ids.get(i).unwrap();
        assert_eq!(escrow_id, u64::from(i + 1));
        let rec = client.get_escrow(&escrow_id);
        assert_eq!(rec.payer, payer);
        assert_eq!(rec.beneficiary, beneficiaries[i as usize]);
        assert_eq!(rec.amount, amounts[i as usize]);
        assert_eq!(rec.status, EscrowStatus::Funded);
    }

    // Optional terms persisted properly.
    assert_eq!(client.get_hashlock(&2), hashlock);
    assert_eq!(client.get_secondary_beneficiary(&2), fallback);
    assert_eq!(client.get_counter(), 5);
    assert_eq!(token_client.balance(&payer), 85_000);
    assert_eq!(token_client.balance(&contract_id), 15_000);
    assert_eq!(
        client.get_token_hourly_volume(&token_client.address),
        15_000
    );
}

#[test]
fn test_batch_create_escrows_multi_token_and_multi_payer_aggregation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer1, _, _, token_a, token_a_admin) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &0);

    let payer2 = Address::generate(&env);
    token_a_admin.mint(&payer2, &20_000);

    let token_b_admin_addr = Address::generate(&env);
    let token_b_contract = env.register_stellar_asset_contract_v2(token_b_admin_addr);
    let token_b = TokenClient::new(&env, &token_b_contract.address());
    StellarAssetClient::new(&env, &token_b_contract.address()).mint(&payer1, &30_000);

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);
    let b4 = Address::generate(&env);
    let b5 = Address::generate(&env);

    // 3 unique (payer, token) pairs across 5 escrows:
    //   (payer1, token_a): 1_000 + 2_000 = 3_000
    //   (payer1, token_b): 4_000 + 6_000 = 10_000
    //   (payer2, token_a): 5_000
    let items = vec![
        &env,
        make_batch_init_param(&env, &payer1, &b1, &token_a.address, 1_000, 1),
        make_batch_init_param(&env, &payer1, &b2, &token_b.address, 4_000, 2),
        make_batch_init_param(&env, &payer1, &b3, &token_a.address, 2_000, 3),
        make_batch_init_param(&env, &payer2, &b4, &token_a.address, 5_000, 4),
        make_batch_init_param(&env, &payer1, &b5, &token_b.address, 6_000, 5),
    ];

    let ids = client.batch_create_escrows(&items);

    // Exactly 3 aggregated SAC transfers across both tokens (not 5).
    let transfer_events = env
        .events()
        .all()
        .iter()
        .filter(|(addr, topics, _)| {
            (*addr == token_a.address || *addr == token_b.address)
                && topics
                    .get(0)
                    .and_then(|t| Symbol::try_from_val(&env, &t).ok())
                    == Some(symbol_short!("transfer"))
        })
        .count();
    assert_eq!(transfer_events, 3);

    assert_eq!(ids.len(), 5);
    assert_eq!(token_a.balance(&payer1), 47_000);
    assert_eq!(token_a.balance(&payer2), 15_000);
    assert_eq!(token_a.balance(&contract_id), 8_000);
    assert_eq!(token_b.balance(&payer1), 20_000);
    assert_eq!(token_b.balance(&contract_id), 10_000);
}

#[test]
fn test_batch_create_escrows_validation_boundaries_and_atomicity() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100_000);

    let single = vec![
        &env,
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_000, 1),
    ];

    // 1. Uninitialized contract rejected.
    assert_eq!(
        client.try_batch_create_escrows(&single),
        Err(Ok(EscrowError::NotInitialized))
    );

    client.init(&admin, &treasury, &100);

    // 2. Empty batch rejected.
    assert_eq!(
        client.try_batch_create_escrows(&Vec::new(&env)),
        Err(Ok(EscrowError::EmptyDisbursement))
    );

    // 3. Exceeding MAX_BATCH_SIZE rejected.
    let mut oversized: Vec<EscrowInitParams> = Vec::new(&env);
    for i in 0..=MAX_BATCH_SIZE {
        oversized.push_back(make_batch_init_param(
            &env,
            &payer,
            &beneficiary,
            &token_client.address,
            100,
            i as u8,
        ));
    }
    assert_eq!(
        client.try_batch_create_escrows(&oversized),
        Err(Ok(EscrowError::TooManyDisbursements))
    );

    // 4. Invalid item in second slot fails atomically with zero token movement.
    let bad_amount = vec![
        &env,
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_000, 1),
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 0, 2),
    ];
    assert_eq!(
        client.try_batch_create_escrows(&bad_amount),
        Err(Ok(EscrowError::ZeroAmount))
    );

    let mut bad_bps_item =
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_000, 3);
    bad_bps_item.cancellation_penalty_bps = 10_001;
    assert_eq!(
        client.try_batch_create_escrows(&vec![&env, bad_bps_item]),
        Err(Ok(EscrowError::InvalidBps))
    );

    let mut bad_rate_item =
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_000, 4);
    bad_rate_item.committed_rate = Some(0);
    assert_eq!(
        client.try_batch_create_escrows(&vec![&env, bad_rate_item]),
        Err(Ok(EscrowError::InvalidCommittedRate))
    );

    let mut overflow_lock =
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_000, 5);
    env.ledger().with_mut(|l| l.timestamp = 1_000);
    overflow_lock.lock_duration = u64::MAX;
    assert_eq!(
        client.try_batch_create_escrows(&vec![&env, overflow_lock]),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );

    // 5. Hourly volume limit enforced cumulatively across batch items.
    client.set_token_volume_limit(&admin, &token_client.address, &2_500);
    let over_limit = vec![
        &env,
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_500, 6),
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 1_500, 7),
    ];
    assert_eq!(
        client.try_batch_create_escrows(&over_limit),
        Err(Ok(EscrowError::HourlyVolumeLimitExceeded))
    );
    client.set_token_volume_limit(&admin, &token_client.address, &0);

    // 6. Restricted corridor (Issue #54) cannot be bypassed via batch_create_escrows.
    client.set_corridor_merkle_root(
        &admin,
        &token_client.address,
        &BytesN::from_array(&env, &[0x99; 32]),
    );
    assert_eq!(
        client.try_batch_create_escrows(&single),
        Err(Ok(EscrowError::Unauthorized))
    );
    client.clear_corridor_merkle_root(&admin, &token_client.address);

    // 7. Token whitelist & clawback policies enforced.
    client.set_token_clawback_flag(&admin, &token_client.address, &true);
    client.set_allow_clawback_tokens(&admin, &false);
    assert_eq!(
        client.try_batch_create_escrows(&single),
        Err(Ok(EscrowError::ClawbackNotAllowed))
    );
    client.set_allow_clawback_tokens(&admin, &true);

    let other_token = Address::generate(&env);
    client.set_token_whitelist(&admin, &other_token, &true);
    assert_eq!(
        client.try_batch_create_escrows(&single),
        Err(Ok(EscrowError::TokenNotWhitelisted))
    );
    client.set_token_whitelist(&admin, &token_client.address, &true);

    // Zero funds or state should have been mutated by any rejected call above.
    assert_eq!(client.get_counter(), 0);
    assert_eq!(token_client.balance(&contract_id), 0);

    // 8. Exact MAX_BATCH_SIZE boundary succeeds.
    let mut max_batch: Vec<EscrowInitParams> = Vec::new(&env);
    for i in 0..MAX_BATCH_SIZE {
        max_batch.push_back(make_batch_init_param(
            &env,
            &payer,
            &beneficiary,
            &token_client.address,
            500,
            i as u8,
        ));
    }
    let ids = client.batch_create_escrows(&max_batch);
    assert_eq!(ids.len(), MAX_BATCH_SIZE);
    assert_eq!(client.get_counter(), u64::from(MAX_BATCH_SIZE));
    assert_eq!(
        token_client.balance(&contract_id),
        500 * i128::from(MAX_BATCH_SIZE)
    );
}

#[test]
fn test_batch_release_success_fees_referrals_and_aggregation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200); // 2% fee

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let referrer = Address::generate(&env);

    // 4 escrows:
    //  #1: 10_000 -> b1 (with referrer): fee=200 (ref=40, treas=160), payout=9_800
    //  #2:  5_000 -> b1 (no referrer):   fee=100 (ref=0,  treas=100), payout=4_900
    //  #3: 10_000 -> b2 (with referrer): fee=200 (ref=40, treas=160), payout=9_800
    //  #4:  5_000 -> b2 (no referrer):   fee=100 (ref=0,  treas=100), payout=4_900
    // Totals: b1=14_700, b2=14_700, referrer=80, treasury=520 (sum=30_000)
    let mut p1 = make_batch_init_param(&env, &payer, &b1, &token_client.address, 10_000, 1);
    p1.referrer = Some(referrer.clone());
    let p2 = make_batch_init_param(&env, &payer, &b1, &token_client.address, 5_000, 2);
    let mut p3 = make_batch_init_param(&env, &payer, &b2, &token_client.address, 10_000, 3);
    p3.referrer = Some(referrer.clone());
    let p4 = make_batch_init_param(&env, &payer, &b2, &token_client.address, 5_000, 4);

    let ids = client.batch_create_escrows(&vec![&env, p1, p2, p3, p4]);
    client.batch_release(&ids);

    // Exactly 4 aggregated outbound transfers (treasury, referrer, b1, b2) rather
    // than 4 payouts + 4 treasury + 2 referral = 10 individual transfers.
    let transfer_events = env
        .events()
        .all()
        .iter()
        .filter(|(addr, topics, _)| {
            *addr == token_client.address
                && topics
                    .get(0)
                    .and_then(|t| Symbol::try_from_val(&env, &t).ok())
                    == Some(symbol_short!("transfer"))
        })
        .count();
    assert_eq!(transfer_events, 4);

    for id in ids.iter() {
        assert_eq!(client.get_escrow(&id).status, EscrowStatus::Disbursed);
    }
    assert_eq!(token_client.balance(&b1), 14_700);
    assert_eq!(token_client.balance(&b2), 14_700);
    assert_eq!(token_client.balance(&referrer), 80);
    assert_eq!(token_client.balance(&treasury), 520);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_batch_release_to_anchor_auth_clawback_and_oracle_disputes() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer1, _, anchor, token_client, token_admin) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &100); // 1% fee

    let payer2 = Address::generate(&env);
    let rogue = Address::generate(&env);
    let admin2 = Address::generate(&env);
    client.add_admin(&admin, &admin2);
    token_admin.mint(&payer2, &20_000);

    // Configure mock rate oracle with 5% max deviation (500 bps) and rate = 1_000.
    let oracle_id = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle_id, 1_000);
    client.configure_rate_oracle(&admin, &oracle_id, &500);

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);

    // #1 (payer1, 10_000, compliant rate 1_000)
    // #2 (payer1, 10_000, deviated rate 500 -> should become Disputed)
    // #3 (payer2, 10_000, no committed rate)
    let mut p1 = make_batch_init_param(&env, &payer1, &b1, &token_client.address, 10_000, 1);
    p1.committed_rate = Some(1_000);
    let mut p2 = make_batch_init_param(&env, &payer1, &b2, &token_client.address, 10_000, 2);
    p2.committed_rate = Some(500);
    let p3 = make_batch_init_param(&env, &payer2, &b3, &token_client.address, 10_000, 3);

    let ids = client.batch_create_escrows(&vec![&env, p1, p2, p3]);
    assert_eq!(ids.len(), 3);

    // Unauthorized rogue rejected.
    assert_eq!(
        client.try_batch_release_to_anchor(&rogue, &anchor, &ids),
        Err(Ok(EscrowError::Unauthorized))
    );
    // payer1 cannot release a batch that includes payer2's escrow (#3).
    assert_eq!(
        client.try_batch_release_to_anchor(&payer1, &anchor, &ids),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Secondary admin releases all 3: #1 and #3 disburse to anchor, #2 is disputed.
    client.batch_release_to_anchor(&admin2, &anchor, &ids);

    // Verify aggregated transfers: only 2 SAC transfers (1 to treasury, 1 to anchor)!
    let transfer_events = env
        .events()
        .all()
        .iter()
        .filter(|(addr, topics, _)| {
            *addr == token_client.address
                && topics
                    .get(0)
                    .and_then(|t| Symbol::try_from_val(&env, &t).ok())
                    == Some(symbol_short!("transfer"))
        })
        .count();
    assert_eq!(transfer_events, 2);

    assert_eq!(client.get_escrow(&1).status, EscrowStatus::Disbursed);
    assert_eq!(client.get_escrow(&2).status, EscrowStatus::Disputed);
    assert_eq!(client.get_escrow(&3).status, EscrowStatus::Disbursed);
    // Payout = 2 * 9_900 = 19_800; treasury = 2 * 100 = 200; contract retains 10_000 for disputed #2.
    assert_eq!(token_client.balance(&anchor), 19_800);
    assert_eq!(token_client.balance(&treasury), 200);
    assert_eq!(token_client.balance(&contract_id), 10_000);

    // Test graceful clawback handling across multiple escrows in a batch.
    // First resolve disputed #2 so contract balance is 0.
    client.resolve_dispute(&2, &admin, &10_000, &0);
    assert_eq!(token_client.balance(&contract_id), 0);

    let claw_ids = client.batch_create_escrows(&vec![
        &env,
        make_batch_init_param(&env, &payer1, &b1, &token_client.address, 6_000, 10),
        make_batch_init_param(&env, &payer1, &b2, &token_client.address, 6_000, 11),
    ]);
    // Simulate external SAC clawback removing 4_000 (leaving 8_000 for 12_000 nominal).
    env.as_contract(&contract_id, || {
        token_client.transfer(&contract_id, &admin, &4_000);
    });
    assert_eq!(token_client.balance(&contract_id), 8_000);

    client.batch_release_to_anchor(&payer1, &anchor, &claw_ids);
    // Escrow 4 distributes 6_000 (5_940 anchor + 60 treasury); Escrow 5 distributes remaining 2_000 (1_980 + 20).
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(token_client.balance(&anchor), 19_800 + 5_940 + 1_980);
    assert_eq!(token_client.balance(&treasury), 200 + 60 + 20);
}

#[test]
fn test_batch_release_error_cases_and_duplicate_protection() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 50_000);

    // 1. Uninitialized rejected.
    assert_eq!(
        client.try_batch_release(&vec![&env, 1]),
        Err(Ok(EscrowError::NotInitialized))
    );

    client.init(&admin, &treasury, &0);

    // 2. Empty and oversized batches rejected.
    assert_eq!(
        client.try_batch_release(&Vec::new(&env)),
        Err(Ok(EscrowError::EmptyDisbursement))
    );
    let mut too_many: Vec<u64> = Vec::new(&env);
    for i in 1..=(u64::from(MAX_BATCH_SIZE) + 1) {
        too_many.push_back(i);
    }
    assert_eq!(
        client.try_batch_release(&too_many),
        Err(Ok(EscrowError::TooManyDisbursements))
    );

    // 3. Create 2 funded escrows.
    let ids = client.batch_create_escrows(&vec![
        &env,
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 5_000, 1),
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 5_000, 2),
    ]);
    assert_eq!(ids, vec![&env, 1, 2]);

    // 4. Duplicate escrow ID rejected atomically (prevents double-spend).
    assert_eq!(
        client.try_batch_release(&vec![&env, 1, 1]),
        Err(Ok(EscrowError::DuplicateEscrowId))
    );
    assert_eq!(client.get_escrow(&1).status, EscrowStatus::Funded);
    assert_eq!(token_client.balance(&contract_id), 10_000);

    // 5. Missing escrow ID rejected atomically.
    assert_eq!(
        client.try_batch_release(&vec![&env, 1, 999]),
        Err(Ok(EscrowError::EscrowNotFound))
    );
    assert_eq!(client.get_escrow(&1).status, EscrowStatus::Funded);

    // 6. Already-disbursed escrow in batch rejected atomically.
    client.release_to_anchor(&1, &payer, &anchor);
    assert_eq!(
        client.try_batch_release(&vec![&env, 2, 1]),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(client.get_escrow(&2).status, EscrowStatus::Funded);
    assert_eq!(token_client.balance(&contract_id), 5_000);
}

#[test]
fn test_gas_benchmark_batch_vs_sequential_create_and_release() {
    const N: u32 = 10;

    // ── Sequential baseline: 10 × create_escrow + 10 × release_to_anchor ────
    let seq_env = Env::default();
    seq_env.mock_all_auths();
    let (seq_client, _, seq_admin, seq_treasury, seq_payer, _, seq_anchor, seq_token, _) =
        setup_test_env(&seq_env, 1_000_000);
    seq_client.init(&seq_admin, &seq_treasury, &200);

    let mut seq_create_cpu: u64 = 0;
    let mut seq_create_mem: u64 = 0;
    let mut seq_ids = std::vec::Vec::new();
    for i in 0..N {
        let ben = Address::generate(&seq_env);
        let id = seq_client.create_escrow(
            &seq_payer,
            &ben,
            &seq_token.address,
            &1_000,
            &BytesN::from_array(&seq_env, &[i as u8; 32]),
            &3_600,
        );
        let budget = seq_env.cost_estimate().budget();
        seq_create_cpu += budget.cpu_instruction_cost();
        seq_create_mem += budget.memory_bytes_cost();
        seq_ids.push(id);
    }

    let mut seq_release_cpu: u64 = 0;
    let mut seq_release_mem: u64 = 0;
    for id in &seq_ids {
        seq_client.release_to_anchor(id, &seq_admin, &seq_anchor);
        let budget = seq_env.cost_estimate().budget();
        seq_release_cpu += budget.cpu_instruction_cost();
        seq_release_mem += budget.memory_bytes_cost();
    }

    // ── Batch invocation: batch_create_escrows(10) + batch_release(10) ──────
    let batch_env = Env::default();
    batch_env.mock_all_auths();
    let (batch_client, _, b_admin, b_treasury, b_payer, _, _, b_token, _) =
        setup_test_env(&batch_env, 1_000_000);
    batch_client.init(&b_admin, &b_treasury, &200);

    let mut batch_items: Vec<EscrowInitParams> = Vec::new(&batch_env);
    for i in 0..N {
        let ben = Address::generate(&batch_env);
        batch_items.push_back(make_batch_init_param(
            &batch_env,
            &b_payer,
            &ben,
            &b_token.address,
            1_000,
            i as u8,
        ));
    }
    let batch_ids = batch_client.batch_create_escrows(&batch_items);
    let batch_create_sample = record_gas(&batch_env, "batch_create_escrows", "N=10 escrows");

    batch_client.batch_release(&batch_ids);
    let batch_release_sample =
        record_gas(&batch_env, "batch_release", "N=10 distinct beneficiaries");

    // ── Batch release to single anchor address: batch_release_to_anchor(10) ─
    let anchor_env = Env::default();
    anchor_env.mock_all_auths();
    let (a_client, _, a_admin, a_treasury, a_payer, _, a_anchor, a_token, _) =
        setup_test_env(&anchor_env, 1_000_000);
    a_client.init(&a_admin, &a_treasury, &200);

    let mut a_items: Vec<EscrowInitParams> = Vec::new(&anchor_env);
    for i in 0..N {
        let ben = Address::generate(&anchor_env);
        a_items.push_back(make_batch_init_param(
            &anchor_env,
            &a_payer,
            &ben,
            &a_token.address,
            1_000,
            i as u8,
        ));
    }
    let a_ids = a_client.batch_create_escrows(&a_items);
    a_client.batch_release_to_anchor(&a_admin, &a_anchor, &a_ids);
    let batch_anchor_sample = record_gas(&anchor_env, "batch_release_to_anchor", "N=10 to anchor");

    // Empirical assertions: batch execution must strictly outperform N sequential calls.
    assert!(
        batch_create_sample.cpu < seq_create_cpu,
        "batch_create_escrows CPU ({}) must be lower than 10x create_escrow ({seq_create_cpu})",
        batch_create_sample.cpu
    );
    assert!(
        batch_create_sample.mem < seq_create_mem,
        "batch_create_escrows mem ({}) must be lower than 10x create_escrow ({seq_create_mem})",
        batch_create_sample.mem
    );
    assert!(
        batch_release_sample.cpu < seq_release_cpu,
        "batch_release CPU ({}) must be lower than 10x release_to_anchor ({seq_release_cpu})",
        batch_release_sample.cpu
    );
    assert!(
        batch_release_sample.mem < seq_release_mem,
        "batch_release mem ({}) must be lower than 10x release_to_anchor ({seq_release_mem})",
        batch_release_sample.mem
    );
    assert!(
        batch_anchor_sample.cpu < batch_release_sample.cpu,
        "batch_release_to_anchor CPU ({}) should save even more than distinct-beneficiary batch_release ({})",
        batch_anchor_sample.cpu,
        batch_release_sample.cpu
    );

    let samples = [
        GasSample {
            entrypoint: "create_escrow (10x seq)",
            payload: "10 individual calls".into(),
            cpu: seq_create_cpu,
            mem: seq_create_mem,
        },
        batch_create_sample,
        GasSample {
            entrypoint: "release_to_anchor (10x seq)",
            payload: "10 individual calls".into(),
            cpu: seq_release_cpu,
            mem: seq_release_mem,
        },
        batch_release_sample,
        batch_anchor_sample,
    ];
    print_gas_table("Batch vs Sequential Gas Benchmark (N = 10)", &samples);
}

// ── Issue #56: Comprehensive contract event indexing schema ──────────────────

struct IndexedEscrowEvent {
    action: Symbol,
    escrow_id: u64,
    token: Address,
    amount: i128,
    payer: Address,
    counterparty: Address,
    profile_hash: BytesN<32>,
}

/// Extracts and validates every standardized `("Escrow", action, escrow_id, token, amount)`
/// contract event emitted by `contract_id` in the most recent invocation.
fn find_indexed_escrow_events(
    env: &Env,
    contract_id: &Address,
) -> std::vec::Vec<IndexedEscrowEvent> {
    let ns = Symbol::new(env, EVENT_NAMESPACE_ESCROW);
    let mut results = std::vec::Vec::new();
    for (addr, topics, data) in env.events().all().iter() {
        if addr != *contract_id || topics.is_empty() {
            continue;
        }
        let first = topics.get(0).unwrap();
        if Symbol::try_from_val(env, &first) != Ok(ns.clone()) {
            continue;
        }
        // Assert exact 5-element Soroban SDK v22 compliant topic layout:
        // [Symbol("Escrow"), Symbol(action), u64, Address, i128]
        assert_eq!(
            topics.len(),
            5,
            "standardized Escrow event must have exactly 5 indexed topics"
        );
        let action = Symbol::try_from_val(env, &topics.get(1).unwrap())
            .expect("topic[1] must be an action Symbol");
        let escrow_id = u64::try_from_val(env, &topics.get(2).unwrap())
            .expect("topic[2] must be escrow_id u64");
        let token = Address::try_from_val(env, &topics.get(3).unwrap())
            .expect("topic[3] must be token Address");
        let amount =
            i128::try_from_val(env, &topics.get(4).unwrap()).expect("topic[4] must be amount i128");
        let (payer, counterparty, profile_hash): (Address, Address, BytesN<32>) =
            <(Address, Address, BytesN<32>)>::try_from_val(env, &data)
                .expect("data payload must decode to (payer, counterparty, profile_hash)");

        results.push(IndexedEscrowEvent {
            action,
            escrow_id,
            token,
            amount,
            payer,
            counterparty,
            profile_hash,
        });
    }
    results
}

#[test]
fn test_indexed_event_schema_core_lifecycle_actions() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200); // 2% fee
    env.ledger().with_mut(|l| l.timestamp = 1_000);

    let profile = BytesN::from_array(&env, &[0x56u8; 32]);

    // 1. created
    let id1 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile,
        &500,
    );
    let created = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].action, Symbol::new(&env, EVENT_ACTION_CREATED));
    assert_eq!(created[0].escrow_id, id1);
    assert_eq!(created[0].token, token_client.address);
    assert_eq!(created[0].amount, 10_000);
    assert_eq!(created[0].payer, payer);
    assert_eq!(created[0].counterparty, beneficiary);
    assert_eq!(created[0].profile_hash, profile);

    // 2. released (release_to_anchor with 2% fee -> 9_800 payout)
    client.release_to_anchor(&id1, &payer, &anchor);
    let released = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
    assert_eq!(released[0].escrow_id, id1);
    assert_eq!(released[0].token, token_client.address);
    assert_eq!(released[0].amount, 9_800);
    assert_eq!(released[0].payer, payer);
    assert_eq!(released[0].counterparty, anchor);
    assert_eq!(released[0].profile_hash, profile);

    // 3. refunded (refund after unlock)
    let id2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &100,
    );
    env.ledger().with_mut(|l| l.timestamp = 1_200);
    client.refund(&id2);
    let refunded = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(refunded.len(), 1);
    assert_eq!(refunded[0].action, Symbol::new(&env, EVENT_ACTION_REFUNDED));
    assert_eq!(refunded[0].escrow_id, id2);
    assert_eq!(refunded[0].token, token_client.address);
    assert_eq!(refunded[0].amount, 5_000);
    assert_eq!(refunded[0].payer, payer);
    assert_eq!(refunded[0].counterparty, beneficiary);
    assert_eq!(refunded[0].profile_hash, profile);

    // 4. disputed (arbiter resolve_dispute)
    let id3 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &8_000,
        &profile,
        &500,
    );
    client.resolve_dispute(&id3, &admin, &4_000, &6_000);
    let disputed = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(disputed.len(), 1);
    assert_eq!(disputed[0].action, Symbol::new(&env, EVENT_ACTION_DISPUTED));
    assert_eq!(disputed[0].escrow_id, id3);
    assert_eq!(disputed[0].token, token_client.address);
    assert_eq!(disputed[0].amount, 8_000);
    assert_eq!(disputed[0].payer, payer);
    assert_eq!(disputed[0].counterparty, beneficiary);
    assert_eq!(disputed[0].profile_hash, profile);
}

#[test]
fn test_indexed_event_schema_extended_lifecycle_paths() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 200_000);
    client.init(&admin, &treasury, &100); // 1% fee
    env.ledger().with_mut(|l| l.timestamp = 10_000);

    let profile = BytesN::from_array(&env, &[0x61u8; 32]);

    // 1. cancel_escrow -> action "refunded" with net refund amount.
    let cancel_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 1_000, // max 10%
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    });
    env.ledger().with_mut(|l| l.timestamp = 10_500); // 50% elapsed -> 5% penalty = 500, refund = 9_500
    client.cancel_escrow(&cancel_id, &payer);
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_REFUNDED));
    assert_eq!(ev[0].escrow_id, cancel_id);
    assert_eq!(ev[0].token, token_client.address);
    assert_eq!(ev[0].amount, 9_500);

    // 2. release_split -> action "released" with net distributable amount.
    let split_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile,
        &1_000,
    );
    let leg_a = Address::generate(&env);
    let leg_b = Address::generate(&env);
    client.release_split(
        &split_id,
        &payer,
        &vec![
            &env,
            commitment(&env, &leg_a, 5_000, 0x01),
            commitment(&env, &leg_b, 4_900, 0x02),
        ],
    );
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
    assert_eq!(ev[0].escrow_id, split_id);
    assert_eq!(ev[0].amount, 9_900);

    // 3. accept_settlement -> action "released".
    let settle_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &6_000,
        &profile,
        &1_000,
    );
    client.propose_settlement(&settle_id, &5_000);
    client.accept_settlement(&settle_id);
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
    assert_eq!(ev[0].escrow_id, settle_id);
    assert_eq!(ev[0].amount, 6_000);

    // 4. release_with_preimage (HTLC) -> action "released".
    let preimage = Bytes::from_slice(&env, b"secret-preimage-56");
    let hashlock: BytesN<32> = env.crypto().sha256(&preimage).into();
    let htlc_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: Some(hashlock),
        secondary_beneficiary: None,
    });
    client.release_with_preimage(&htlc_id, &preimage);
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
    assert_eq!(ev[0].escrow_id, htlc_id);
    assert_eq!(ev[0].amount, 9_900);

    // 5. redirect_disbursement (secondary fallback) -> action "released" with fallback address.
    let fallback = Address::generate(&env);
    let fb_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 10_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: Some(fallback.clone()),
    });
    client.redirect_disbursement(&fb_id, &payer);
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
    assert_eq!(ev[0].escrow_id, fb_id);
    assert_eq!(ev[0].amount, 9_900);
    assert_eq!(ev[0].counterparty, fallback);

    // 6. Rate oracle deviation -> action "disputed".
    let oracle_id = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle_id, 2_000);
    client.configure_rate_oracle(&admin, &oracle_id, &100); // 1% max deviation
    let rate_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 7_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: Some(1_000),
        hashlock: None,
        secondary_beneficiary: None,
    });
    client.release_to_anchor(&rate_id, &payer, &anchor);
    let ev = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].action, Symbol::new(&env, EVENT_ACTION_DISPUTED));
    assert_eq!(ev[0].escrow_id, rate_id);
    assert_eq!(ev[0].token, token_client.address);
    assert_eq!(ev[0].amount, 7_000);
}

#[test]
fn test_indexed_event_schema_batch_and_sdk_v22_compliance() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, _, _, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &200); // 2% fee

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);

    // Batch create emits one standardized ("Escrow", "created", id, token, amount) per escrow.
    let items = vec![
        &env,
        make_batch_init_param(&env, &payer, &b1, &token_client.address, 2_000, 1),
        make_batch_init_param(&env, &payer, &b2, &token_client.address, 4_000, 2),
        make_batch_init_param(&env, &payer, &b3, &token_client.address, 6_000, 3),
    ];
    let ids = client.batch_create_escrows(&items);
    let created = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(created.len(), 3);
    let expected_amounts = [2_000i128, 4_000, 6_000];
    let expected_bens = [b1.clone(), b2.clone(), b3.clone()];
    for i in 0..3 {
        assert_eq!(created[i].action, Symbol::new(&env, EVENT_ACTION_CREATED));
        assert_eq!(created[i].escrow_id, ids.get(i as u32).unwrap());
        assert_eq!(created[i].token, token_client.address);
        assert_eq!(created[i].amount, expected_amounts[i]);
        assert_eq!(created[i].counterparty, expected_bens[i]);
    }

    // Batch release emits one standardized ("Escrow", "released", id, token, payout) per escrow.
    client.batch_release(&ids);
    let released = find_indexed_escrow_events(&env, &contract_id);
    assert_eq!(released.len(), 3);
    let expected_payouts = [1_960i128, 3_920, 5_880]; // 2% fee deducted
    for i in 0..3 {
        assert_eq!(released[i].action, Symbol::new(&env, EVENT_ACTION_RELEASED));
        assert_eq!(released[i].escrow_id, ids.get(i as u32).unwrap());
        assert_eq!(released[i].token, token_client.address);
        assert_eq!(released[i].amount, expected_payouts[i]);
        assert_eq!(released[i].counterparty, expected_bens[i]);
    }

    // Failed/reverted operation emits zero standardized Escrow events.
    let res = client.try_create_escrow(
        &payer,
        &b1,
        &token_client.address,
        &0,
        &BytesN::from_array(&env, &[0u8; 32]),
        &100,
    );
    assert_eq!(res, Err(Ok(EscrowError::ZeroAmount)));
    assert!(find_indexed_escrow_events(&env, &contract_id).is_empty());
}

// ── Issue #68: Automated ledger sequence checkpointing ───────────────────────

#[test]
fn test_ledger_sequence_checkpoint_creation_and_core_transitions() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 100_000);
    client.init(&admin, &treasury, &100);

    let profile = BytesN::from_array(&env, &[0x68u8; 32]);

    // Missing escrow returns EscrowNotFound.
    assert_eq!(
        client.try_get_escrow_checkpoint(&999),
        Err(Ok(EscrowError::EscrowNotFound))
    );

    // 1. Creation at ledger 100 stamps last_ledger_sequence = 100.
    env.ledger().with_mut(|l| {
        l.sequence_number = 100;
        l.timestamp = 1_000;
    });
    let id1 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile,
        &500,
    );
    assert_eq!(client.get_escrow(&id1).last_ledger_sequence, 100);
    assert_eq!(client.get_escrow_checkpoint(&id1), 100);

    // Advancing the ledger without state changes leaves the checkpoint unchanged.
    env.ledger().with_mut(|l| l.sequence_number = 142);
    assert_eq!(client.get_escrow_checkpoint(&id1), 100);

    // Release at ledger 142 advances checkpoint to 142.
    client.release_to_anchor(&id1, &payer, &anchor);
    assert_eq!(client.get_escrow(&id1).last_ledger_sequence, 142);
    assert_eq!(client.get_escrow_checkpoint(&id1), 142);

    // Failed duplicate release at ledger 999 must not alter checkpoint.
    env.ledger().with_mut(|l| l.sequence_number = 999);
    assert_eq!(
        client.try_release_to_anchor(&id1, &payer, &anchor),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(client.get_escrow_checkpoint(&id1), 142);

    // 2. Refund transitions checkpoint from 200 -> 275.
    env.ledger().with_mut(|l| {
        l.sequence_number = 200;
        l.timestamp = 2_000;
    });
    let id2 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &100,
    );
    assert_eq!(client.get_escrow_checkpoint(&id2), 200);

    env.ledger().with_mut(|l| {
        l.sequence_number = 275;
        l.timestamp = 2_200;
    });
    client.refund(&id2);
    assert_eq!(client.get_escrow(&id2).last_ledger_sequence, 275);
    assert_eq!(client.get_escrow_checkpoint(&id2), 275);

    // 3. Dispute resolution transitions checkpoint from 300 -> 388.
    env.ledger().with_mut(|l| l.sequence_number = 300);
    let id3 = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &8_000,
        &profile,
        &500,
    );
    assert_eq!(client.get_escrow_checkpoint(&id3), 300);

    env.ledger().with_mut(|l| l.sequence_number = 388);
    client.resolve_dispute(&id3, &admin, &5_000, &5_000);
    assert_eq!(client.get_escrow(&id3).last_ledger_sequence, 388);
    assert_eq!(client.get_escrow_checkpoint(&id3), 388);
}

#[test]
fn test_ledger_sequence_checkpoint_extended_and_batch_transitions() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 200_000);
    client.init(&admin, &treasury, &100);

    let profile = BytesN::from_array(&env, &[0x69u8; 32]);

    // 1. cancel_escrow: 400 -> 415
    env.ledger().with_mut(|l| {
        l.sequence_number = 400;
        l.timestamp = 10_000;
    });
    let cancel_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &4_000,
        &profile,
        &1_000,
    );
    assert_eq!(client.get_escrow_checkpoint(&cancel_id), 400);
    env.ledger().with_mut(|l| {
        l.sequence_number = 415;
        l.timestamp = 10_100;
    });
    client.cancel_escrow(&cancel_id, &payer);
    assert_eq!(client.get_escrow_checkpoint(&cancel_id), 415);

    // 2. release_split: 420 -> 450
    env.ledger().with_mut(|l| l.sequence_number = 420);
    let split_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile,
        &1_000,
    );
    assert_eq!(client.get_escrow_checkpoint(&split_id), 420);
    env.ledger().with_mut(|l| l.sequence_number = 450);
    let leg = Address::generate(&env);
    client.release_split(
        &split_id,
        &payer,
        &vec![&env, commitment(&env, &leg, 9_900, 1)],
    );
    assert_eq!(client.get_escrow_checkpoint(&split_id), 450);

    // 3. accept_settlement: 460 -> 490
    env.ledger().with_mut(|l| l.sequence_number = 460);
    let settle_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
    );
    client.propose_settlement(&settle_id, &5_000);
    env.ledger().with_mut(|l| l.sequence_number = 490);
    client.accept_settlement(&settle_id);
    assert_eq!(client.get_escrow_checkpoint(&settle_id), 490);

    // 4. release_with_preimage: 500 -> 510
    let preimage = Bytes::from_slice(&env, b"checkpoint-htlc-secret");
    let hashlock: BytesN<32> = env.crypto().sha256(&preimage).into();
    env.ledger().with_mut(|l| l.sequence_number = 500);
    let htlc_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 5_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: Some(hashlock),
        secondary_beneficiary: None,
    });
    assert_eq!(client.get_escrow_checkpoint(&htlc_id), 500);
    env.ledger().with_mut(|l| l.sequence_number = 510);
    client.release_with_preimage(&htlc_id, &preimage);
    assert_eq!(client.get_escrow_checkpoint(&htlc_id), 510);

    // 5. redirect_disbursement: 520 -> 530
    let fallback = Address::generate(&env);
    env.ledger().with_mut(|l| l.sequence_number = 520);
    let fb_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 5_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: Some(fallback),
    });
    assert_eq!(client.get_escrow_checkpoint(&fb_id), 520);
    env.ledger().with_mut(|l| l.sequence_number = 530);
    client.redirect_disbursement(&fb_id, &payer);
    assert_eq!(client.get_escrow_checkpoint(&fb_id), 530);

    // 6. handle_clawback (540 -> 555) and sync_clawback (555 -> 565)
    env.ledger().with_mut(|l| l.sequence_number = 540);
    let claw_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile,
        &1_000,
    );
    assert_eq!(client.get_escrow_checkpoint(&claw_id), 540);
    env.ledger().with_mut(|l| l.sequence_number = 555);
    client.handle_clawback(&claw_id, &2_000);
    assert_eq!(client.get_escrow_checkpoint(&claw_id), 555);

    env.as_contract(&contract_id, || {
        token_client.transfer(&contract_id, &admin, &3_000);
    });
    env.ledger().with_mut(|l| l.sequence_number = 565);
    client.sync_clawback(&claw_id);
    assert_eq!(client.get_escrow_checkpoint(&claw_id), 565);

    // 7. Oracle rate dispute (570 -> 585) then resolve_dispute (585 -> 600)
    let oracle_id = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle_id, 2_000);
    client.configure_rate_oracle(&admin, &oracle_id, &100);
    env.ledger().with_mut(|l| l.sequence_number = 570);
    let rate_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 6_000,
        profile_hash: profile.clone(),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: Some(1_000),
        hashlock: None,
        secondary_beneficiary: None,
    });
    assert_eq!(client.get_escrow_checkpoint(&rate_id), 570);
    env.ledger().with_mut(|l| l.sequence_number = 585);
    client.release_to_anchor(&rate_id, &payer, &anchor);
    assert_eq!(client.get_escrow(&rate_id).status, EscrowStatus::Disputed);
    assert_eq!(client.get_escrow_checkpoint(&rate_id), 585);

    env.ledger().with_mut(|l| l.sequence_number = 600);
    client.resolve_dispute(&rate_id, &admin, &10_000, &0);
    assert_eq!(client.get_escrow_checkpoint(&rate_id), 600);

    // 8. batch_create_escrows (700) and batch_release (750)
    env.ledger().with_mut(|l| l.sequence_number = 700);
    let b_ids = client.batch_create_escrows(&vec![
        &env,
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 2_000, 1),
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 3_000, 2),
    ]);
    for id in b_ids.iter() {
        assert_eq!(client.get_escrow_checkpoint(&id), 700);
    }
    env.ledger().with_mut(|l| l.sequence_number = 750);
    client.batch_release(&b_ids);
    for id in b_ids.iter() {
        assert_eq!(client.get_escrow_checkpoint(&id), 750);
    }

    // 9. Realistic mainnet-scale ledger sequence numbers (50_000_000 -> 50_012_345).
    let high_env = Env::default();
    high_env.mock_all_auths();
    high_env
        .ledger()
        .with_mut(|l| l.sequence_number = 50_000_000);
    let (h_client, _, h_admin, h_treasury, h_payer, h_ben, h_anchor, h_token, _) =
        setup_test_env(&high_env, 10_000);
    h_client.init(&h_admin, &h_treasury, &0);
    let high_id = h_client.create_escrow(
        &h_payer,
        &h_ben,
        &h_token.address,
        &1_000,
        &BytesN::from_array(&high_env, &[0x69u8; 32]),
        &100,
    );
    assert_eq!(h_client.get_escrow_checkpoint(&high_id), 50_000_000);
    high_env
        .ledger()
        .with_mut(|l| l.sequence_number = 50_012_345);
    h_client.release_to_anchor(&high_id, &h_payer, &h_anchor);
    assert_eq!(h_client.get_escrow_checkpoint(&high_id), 50_012_345);
}

#[test]
fn test_update_beneficiary_by_payer_updates_record_and_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    let profile_hash = BytesN::from_array(&env, &[0x71u8; 32]);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &profile_hash,
        &1_000,
    );
    let new_beneficiary = Address::generate(&env);
    env.ledger().with_mut(|l| l.sequence_number = 42);
    env.ledger().with_mut(|l| l.timestamp = 50);

    assert!(client
        .try_update_beneficiary(&escrow_id, &payer, &new_beneficiary)
        .is_ok());

    let events = env.events().all();
    let updated_event = events
        .iter()
        .find(|event| {
            if event.0 != contract_id || event.1.len() != 2 {
                return false;
            }
            let topic = Symbol::try_from_val(&env, &event.1.get(0).unwrap());
            let topic_id = u64::try_from_val(&env, &event.1.get(1).unwrap());
            topic == Ok(Symbol::new(&env, "beneficiary_updated")) && topic_id == Ok(escrow_id)
        })
        .expect("beneficiary_updated event not found");
    let (old_beneficiary, emitted_new_beneficiary): (Address, Address) =
        <(Address, Address)>::try_from_val(&env, &updated_event.2).unwrap();
    assert_eq!(old_beneficiary, beneficiary);
    assert_eq!(emitted_new_beneficiary, new_beneficiary);

    let updated = client.get_escrow(&escrow_id);
    assert_eq!(updated.beneficiary, new_beneficiary);
    assert_eq!(updated.payer, payer);
    assert_eq!(updated.token, token_client.address);
    assert_eq!(updated.amount, 10_000);
    assert_eq!(updated.profile_hash, profile_hash);
    assert_eq!(updated.status, EscrowStatus::Funded);
    assert_eq!(updated.unlock_timestamp, 1_000);
    assert_eq!(updated.last_ledger_sequence, 42);
    assert_eq!(client.get_escrow_checkpoint(&escrow_id), 42);

    client.propose_settlement(&escrow_id, &0);
    assert_eq!(
        client.try_accept_settlement_by(&escrow_id, &beneficiary),
        Err(Ok(EscrowError::Unauthorized))
    );
    client.accept_settlement_by(&escrow_id, &new_beneficiary);
    assert_eq!(token_client.balance(&beneficiary), 0);
    assert_eq!(token_client.balance(&new_beneficiary), 10_000);
}

#[test]
fn test_update_beneficiary_rejects_non_payer_callers() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &0);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &BytesN::from_array(&env, &[0x72u8; 32]),
        &1_000,
    );
    let new_beneficiary = Address::generate(&env);
    let stranger = Address::generate(&env);

    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &stranger, &new_beneficiary),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &beneficiary, &new_beneficiary),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &admin, &new_beneficiary),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(client.get_escrow(&escrow_id).beneficiary, beneficiary);
}

#[test]
fn test_update_beneficiary_rejects_zero_and_identical_replacements() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &0);
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &BytesN::from_array(&env, &[0x73u8; 32]),
        &1_000,
    );
    let zero_account = Address::from_str(
        &env,
        "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    );
    let zero_contract = Address::from_str(
        &env,
        "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4",
    );

    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &payer, &zero_account),
        Err(Ok(EscrowError::ZeroAddress))
    );
    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &payer, &zero_contract),
        Err(Ok(EscrowError::ZeroAddress))
    );
    assert_eq!(
        client.try_update_beneficiary(&escrow_id, &payer, &beneficiary),
        Err(Ok(EscrowError::BeneficiaryUnchanged))
    );
    assert_eq!(client.get_escrow(&escrow_id).beneficiary, beneficiary);
}

#[test]
fn test_update_beneficiary_rejects_disputed_disbursed_and_refunded_escrows() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 40_000);
    client.init(&admin, &treasury, &0);
    let profile = BytesN::from_array(&env, &[0x74u8; 32]);
    let new_beneficiary = Address::generate(&env);

    let disputed_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
    );
    client.resolve_dispute(&disputed_id, &admin, &5_000, &5_000);
    assert_eq!(
        client.get_escrow(&disputed_id).status,
        EscrowStatus::Disputed
    );
    assert_eq!(
        client.try_update_beneficiary(&disputed_id, &payer, &new_beneficiary),
        Err(Ok(EscrowError::InvalidStatus))
    );

    let disbursed_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
    );
    client.release_to_anchor(&disbursed_id, &payer, &anchor);
    assert_eq!(
        client.get_escrow(&disbursed_id).status,
        EscrowStatus::Disbursed
    );
    assert_eq!(
        client.try_update_beneficiary(&disbursed_id, &payer, &new_beneficiary),
        Err(Ok(EscrowError::InvalidStatus))
    );

    let refunded_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &profile,
        &1_000,
    );
    client.cancel_escrow(&refunded_id, &payer);
    assert_eq!(
        client.get_escrow(&refunded_id).status,
        EscrowStatus::Refunded
    );
    assert_eq!(
        client.try_update_beneficiary(&refunded_id, &payer, &new_beneficiary),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_update_beneficiary_requires_initialization_and_existing_escrow() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, _, _, _, _) = setup_test_env(&env, 10_000);
    let new_beneficiary = Address::generate(&env);

    assert_eq!(
        client.try_update_beneficiary(&1, &payer, &new_beneficiary),
        Err(Ok(EscrowError::NotInitialized))
    );

    client.init(&admin, &treasury, &0);
    assert_eq!(
        client.try_update_beneficiary(&99, &payer, &new_beneficiary),
        Err(Ok(EscrowError::EscrowNotFound))
    );
}

#[test]
fn test_preview_payout_zero_fee_and_uninitialized_default() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 10_000);

    assert_eq!(client.preview_payout(&9_999, &true), (0, 0, 9_999));

    client.init(&admin, &treasury, &0);

    assert_eq!(client.preview_payout(&10_000, &false), (0, 0, 10_000));
    assert_eq!(client.preview_payout(&10_001, &true), (0, 0, 10_001));
    assert_eq!(client.preview_payout(&1, &false), (0, 0, 1));
}

#[test]
fn test_preview_payout_odd_stroop_rounding() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    assert_eq!(client.preview_payout(&9_999, &false), (199, 0, 9_800));
    assert_eq!(client.preview_payout(&9_999, &true), (199, 39, 9_800));
    assert_eq!(client.preview_payout(&333, &false), (6, 0, 327));
    assert_eq!(client.preview_payout(&333, &true), (6, 1, 327));
    assert_eq!(client.preview_payout(&50, &false), (1, 0, 49));
    assert_eq!(client.preview_payout(&50, &true), (1, 0, 49));
    assert_eq!(client.preview_payout(&1, &true), (0, 0, 1));
    assert_eq!(client.preview_payout(&10_001, &true), (200, 40, 9_801));
}

#[test]
fn test_preview_payout_max_fee_bps_boundaries() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, _, _, _, _, _) = setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &MAX_FEE_BPS);

    assert_eq!(client.preview_payout(&10_000, &false), (250, 0, 9_750));
    assert_eq!(client.preview_payout(&10_000, &true), (250, 50, 9_750));
    assert_eq!(client.preview_payout(&9_999, &false), (249, 0, 9_750));
    assert_eq!(client.preview_payout(&9_999, &true), (249, 49, 9_750));
    assert_eq!(client.preview_payout(&19_999, &true), (499, 99, 19_500));
    assert_eq!(client.preview_payout(&10, &true), (0, 0, 10));
    assert_eq!(client.preview_payout(&9, &true), (0, 0, 9));
    assert_eq!(client.preview_payout(&1, &false), (0, 0, 1));
}

#[test]
fn test_preview_payout_matches_release_to_anchor_settlement() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 30_000);
    client.init(&admin, &treasury, &200);
    let referrer = Address::generate(&env);

    let with_referrer_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary: beneficiary.clone(),
        token: token_client.address.clone(),
        amount: 9_999,
        profile_hash: BytesN::from_array(&env, &[0x91u8; 32]),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: Some(referrer.clone()),
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    });
    let preview_with_referrer = client.preview_payout(&9_999, &true);
    assert_eq!(preview_with_referrer, (199, 39, 9_800));

    client.release_to_anchor(&with_referrer_id, &payer, &anchor);
    assert_eq!(token_client.balance(&treasury), 160);
    assert_eq!(token_client.balance(&referrer), 39);
    assert_eq!(token_client.balance(&anchor), 9_800);
    assert_eq!(
        preview_with_referrer.0,
        token_client.balance(&treasury) + token_client.balance(&referrer)
    );
    assert_eq!(preview_with_referrer.1, token_client.balance(&referrer));
    assert_eq!(preview_with_referrer.2, token_client.balance(&anchor));

    let without_referrer_id = client.create_escrow_with_params(&EscrowInitParams {
        payer: payer.clone(),
        beneficiary,
        token: token_client.address.clone(),
        amount: 9_999,
        profile_hash: BytesN::from_array(&env, &[0x92u8; 32]),
        lock_duration: 1_000,
        cancellation_penalty_bps: 0,
        referrer: None,
        committed_rate: None,
        hashlock: None,
        secondary_beneficiary: None,
    });
    let preview_without_referrer = client.preview_payout(&9_999, &false);
    assert_eq!(preview_without_referrer, (199, 0, 9_800));

    client.release_to_anchor(&without_referrer_id, &payer, &anchor);
    assert_eq!(token_client.balance(&treasury), 359);
    assert_eq!(token_client.balance(&anchor), 19_600);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn test_extend_lock_duration_updates_deadline_and_emits_event() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, contract_id, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);

    let before = client.get_escrow(&escrow_id);
    assert_eq!(before.unlock_timestamp, 1_000);

    client.extend_lock_duration(&escrow_id, &payer, &500);

    // Capture events before another contract invocation replaces the event set.
    let events = env.events().all();

    let after = client.get_escrow(&escrow_id);
    assert_eq!(after.unlock_timestamp, 1_500);
    assert_eq!(after.payer, before.payer);
    assert_eq!(after.beneficiary, before.beneficiary);
    assert_eq!(after.amount, before.amount);
    assert_eq!(after.status, EscrowStatus::Funded);

    let event = events
        .iter()
        .find(|event| {
            if event.0 != contract_id || event.1.len() != 2 {
                return false;
            }
            let topic = Symbol::try_from_val(&env, &event.1.get(0).unwrap());
            let id = u64::try_from_val(&env, &event.1.get(1).unwrap());
            topic == Ok(Symbol::new(&env, "lock_extended")) && id == Ok(escrow_id)
        })
        .expect("lock_extended event not found");

    let (previous, updated, extra): (u64, u64, u64) =
        <(u64, u64, u64)>::try_from_val(&env, &event.2).unwrap();

    assert_eq!(previous, 1_000);
    assert_eq!(updated, 1_500);
    assert_eq!(extra, 500);
}

#[test]
fn test_extend_lock_duration_rejects_non_payer() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, _, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);
    let other_caller = Address::generate(&env);

    assert_eq!(
        client.try_extend_lock_duration(&escrow_id, &other_caller, &100),
        Err(Ok(EscrowError::Unauthorized))
    );
}

#[test]
fn test_extend_lock_duration_rejects_zero_extra_seconds() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);

    assert_eq!(
        client.try_extend_lock_duration(&escrow_id, &payer, &0),
        Err(Ok(EscrowError::InvalidExtension))
    );
}

#[test]
fn test_extend_lock_duration_rejects_expired_escrow() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);

    env.ledger().with_mut(|ledger| ledger.timestamp = 1_000);

    assert_eq!(
        client.try_extend_lock_duration(&escrow_id, &payer, &100),
        Err(Ok(EscrowError::UnlockTimePassed))
    );
}

#[test]
fn test_extend_lock_duration_rejects_non_funded_escrow() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[42u8; 32]),
        &1_000,
    );

    client.release_to_anchor(&escrow_id, &payer, &anchor);

    assert_eq!(
        client.try_extend_lock_duration(&escrow_id, &payer, &100),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_extend_lock_duration_rejects_timestamp_overflow() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 10_000);
    client.init(&admin, &treasury, &200);

    env.ledger().with_mut(|ledger| ledger.timestamp = 0);

    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[43u8; 32]),
        &u64::MAX,
    );

    assert_eq!(
        client.try_extend_lock_duration(&escrow_id, &payer, &1),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );
}

#[test]
fn test_extend_lock_duration_requires_payer_auth() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, _, _, _, payer, _, escrow_id) = setup_funded_escrow(&env, 200, 10_000);

    client.extend_lock_duration(&escrow_id, &payer, &100);

    let auths = env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, payer);
}

// ---------------------------------------------------------------------------
// Error telemetry refinements (Issue 27): every new code is reachable and
// surfaces with its exact numeric value.
// ---------------------------------------------------------------------------

#[test]
fn test_error_codes_are_stable_and_distinct() {
    let codes = [
        (EscrowError::NotInitialized, 1u32),
        (EscrowError::NoStakeFound, 38),
        (EscrowError::DuplicateEscrowId, 39),
        (EscrowError::InvalidOracleRate, 40),
        (EscrowError::InvalidCommittedRate, 41),
        (EscrowError::ZeroAddress, 42),
        (EscrowError::BeneficiaryUnchanged, 43),
        (EscrowError::InvalidStreamParams, 44),
        (EscrowError::StreamTerminated, 45),
        (EscrowError::InvalidExtension, 46),
        (EscrowError::StorageCorrupted, 47),
    ];
    for (err, code) in codes {
        assert_eq!(err as u32, code);
    }
}

#[test]
fn test_create_stream_rejects_invalid_params_with_specific_code() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 100);
    client.init(&admin, &treasury, &0);
    assert_eq!(
        client.try_create_stream(&payer, &beneficiary, &token_client.address, &0, &10),
        Err(Ok(EscrowError::InvalidStreamParams))
    );
    assert_eq!(
        client.try_create_stream(&payer, &beneficiary, &token_client.address, &-1, &10),
        Err(Ok(EscrowError::InvalidStreamParams))
    );
    assert_eq!(
        client.try_create_stream(&payer, &beneficiary, &token_client.address, &3, &0),
        Err(Ok(EscrowError::InvalidStreamParams))
    );
}

#[test]
fn test_invalid_committed_rate_rejected_with_specific_code() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    for rate in [0i128, -5] {
        let mut params =
            make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 5_000, 9);
        params.committed_rate = Some(rate);
        assert_eq!(
            client.try_create_escrow_with_params(&params),
            Err(Ok(EscrowError::InvalidCommittedRate))
        );
        assert_eq!(
            client.try_batch_create_escrows(&vec![&env, params]),
            Err(Ok(EscrowError::InvalidCommittedRate))
        );
    }
}

#[test]
fn test_non_positive_oracle_rate_rejected_with_specific_code() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);
    let oracle = env.register(MockRateOracle, ());
    set_mock_rate(&env, &oracle, 100);
    client.configure_rate_oracle(&admin, &oracle, &1_000);

    let mut params =
        make_batch_init_param(&env, &payer, &beneficiary, &token_client.address, 10_000, 7);
    params.committed_rate = Some(100);
    let escrow_id = client.create_escrow_with_params(&params);

    set_mock_rate(&env, &oracle, 0);
    assert_eq!(
        client.try_release_to_anchor(&escrow_id, &payer, &anchor),
        Err(Ok(EscrowError::InvalidOracleRate))
    );
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);
}

// ============================================================================
// Issue 44 — Dynamic tiered platform fee with 7-day timelock and fee cap
// ============================================================================

#[test]
fn test_fee_config_timelock_and_apply() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
        setup_test_env(&env, 50_000);
    client.init(&admin, &treasury, &100);

    let config = client.get_fee_config();
    assert_eq!(
        config,
        FeeConfig {
            fee_recipient: treasury.clone(),
            fee_bps: 100,
            pending_fee_change: None,
        }
    );

    // Non-admin cannot propose a fee update.
    assert_eq!(
        client.try_propose_fee_update(&payer, &200),
        Err(Ok(EscrowError::Unauthorized))
    );
    // Fee proposals above the 250 bps hard ceiling are rejected.
    assert_eq!(
        client.try_propose_fee_update(&admin, &251),
        Err(Ok(EscrowError::InvalidBps))
    );
    // Applying without a pending proposal is rejected.
    assert_eq!(
        client.try_apply_fee_update(&admin),
        Err(Ok(EscrowError::FeeUpdateNotProposed))
    );

    env.ledger().with_mut(|l| l.timestamp = 10_000);
    client.propose_fee_update(&admin, &250);
    let pending = client.get_fee_config().pending_fee_change.unwrap();
    assert_eq!(pending.get(0).unwrap(), 250);
    assert_eq!(pending.get(1).unwrap(), 10_000);

    // Before the 7-day timelock the update cannot be applied.
    env.ledger()
        .with_mut(|l| l.timestamp = 10_000 + FEE_TIMELOCK_SECONDS - 1);
    assert_eq!(
        client.try_apply_fee_update(&admin),
        Err(Ok(EscrowError::FeeTimelockNotMet))
    );
    assert_eq!(client.get_fee_config().fee_bps, 100);

    // Non-admin cannot apply even after the timelock.
    env.ledger()
        .with_mut(|l| l.timestamp = 10_000 + FEE_TIMELOCK_SECONDS);
    assert_eq!(
        client.try_apply_fee_update(&payer),
        Err(Ok(EscrowError::Unauthorized))
    );

    client.apply_fee_update(&admin);
    let updated = client.get_fee_config();
    assert_eq!(updated.fee_bps, 250);
    assert!(updated.pending_fee_change.is_none());
    assert_eq!(client.get_fee_bps(), 250);

    // Fee is deducted on release and routed to the configured fee recipient.
    let escrow_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[71u8; 32]),
        &1_000,
    );
    client.release_to_anchor(&escrow_id, &payer, &anchor);
    assert_eq!(token_client.balance(&treasury), 250);
    assert_eq!(token_client.balance(&anchor), 9_750);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(
        token_client.balance(&treasury) + token_client.balance(&anchor),
        10_000
    );
}

#[test]
fn test_fee_deduction_invariant_preserves_deposit_exactly() {
    let env = Env::default();
    env.mock_all_auths();

    for amount in [1i128, 9, 10, 9_999, 12_345, 1_000_000] {
        let (client, contract_id, admin, treasury, payer, beneficiary, anchor, token_client, _) =
            setup_test_env(&env, amount);
        client.init(&admin, &treasury, &MAX_FEE_BPS);

        let referrer = Address::generate(&env);
        let escrow_id = client.create_escrow_with_params(&EscrowInitParams {
            payer: payer.clone(),
            beneficiary: beneficiary.clone(),
            token: token_client.address.clone(),
            amount,
            profile_hash: BytesN::from_array(&env, &[72u8; 32]),
            lock_duration: 1_000,
            cancellation_penalty_bps: 0,
            referrer: Some(referrer.clone()),
            committed_rate: None,
            hashlock: None,
            secondary_beneficiary: None,
        });

        client.release_to_anchor(&escrow_id, &payer, &anchor);

        let fee_to_treasury = token_client.balance(&treasury);
        let fee_to_referrer = token_client.balance(&referrer);
        let disbursed = token_client.balance(&anchor);
        assert_eq!(
            disbursed + fee_to_treasury + fee_to_referrer,
            amount,
            "disbursed + fee must equal initial deposit for amount={amount}"
        );
        assert_eq!(token_client.balance(&contract_id), 0);
    }
}

// ============================================================================
// Issue 45 — Milestone-based phased escrow disbursement
// ============================================================================

fn milestone(env: &Env, amount: i128, tag: u8) -> Milestone {
    Milestone {
        amount,
        description_hash: BytesN::from_array(env, &[tag; 32]),
        status: MilestoneStatus::Pending,
    }
}

#[test]
fn test_milestone_sequential_settlement() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let escrow_id = client.create_escrow_with_milestones(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[80u8; 32]),
        &1_000,
        &vec![
            &env,
            milestone(&env, 4_000, 1),
            milestone(&env, 3_000, 2),
            milestone(&env, 3_000, 3),
        ],
    );

    assert_eq!(token_client.balance(&payer), 10_000);
    assert_eq!(token_client.balance(&contract_id), 10_000);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);

    client.release_milestone(&escrow_id, &0);
    let after_first = client.get_escrow_milestones(&escrow_id);
    assert_eq!(
        after_first.get(0).unwrap().status,
        MilestoneStatus::Approved
    );
    assert_eq!(after_first.get(1).unwrap().status, MilestoneStatus::Pending);
    assert_eq!(token_client.balance(&beneficiary), 4_000);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);

    // Releasing an already-approved milestone fails.
    assert_eq!(
        client.try_release_milestone(&escrow_id, &0),
        Err(Ok(EscrowError::MilestoneNotPending))
    );

    client.release_milestone(&escrow_id, &1);
    assert_eq!(token_client.balance(&beneficiary), 7_000);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);

    client.release_milestone(&escrow_id, &2);
    assert_eq!(token_client.balance(&beneficiary), 10_000);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
}

#[test]
fn test_milestone_out_of_order_settlement_and_fee() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &100);

    let escrow_id = client.create_escrow_with_milestones(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[81u8; 32]),
        &1_000,
        &vec![
            &env,
            milestone(&env, 2_000, 4),
            milestone(&env, 5_000, 5),
            milestone(&env, 3_000, 6),
        ],
    );

    // Settle non-sequential indices: 2, then 0, then 1.
    client.release_milestone(&escrow_id, &2);
    assert_eq!(token_client.balance(&beneficiary), 2_970);
    assert_eq!(token_client.balance(&treasury), 30);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Funded);

    client.release_milestone(&escrow_id, &0);
    assert_eq!(token_client.balance(&beneficiary), 4_950);
    assert_eq!(token_client.balance(&treasury), 50);

    client.release_milestone(&escrow_id, &1);
    assert_eq!(token_client.balance(&beneficiary), 9_900);
    assert_eq!(token_client.balance(&treasury), 100);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(
        client.get_escrow(&escrow_id).status,
        EscrowStatus::Disbursed
    );
    assert_eq!(
        token_client.balance(&beneficiary) + token_client.balance(&treasury),
        10_000
    );

    let stored = client.get_escrow_milestones(&escrow_id);
    for i in 0..3 {
        assert_eq!(stored.get(i).unwrap().status, MilestoneStatus::Approved);
    }
}

#[test]
fn test_refund_unreleased_milestones_post_timeout() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, contract_id, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let escrow_id = client.create_escrow_with_milestones(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &BytesN::from_array(&env, &[82u8; 32]),
        &1_000,
        &vec![
            &env,
            milestone(&env, 4_000, 7),
            milestone(&env, 3_000, 8),
            milestone(&env, 3_000, 9),
        ],
    );

    client.release_milestone(&escrow_id, &1);
    assert_eq!(token_client.balance(&beneficiary), 3_000);
    assert_eq!(token_client.balance(&contract_id), 7_000);

    // Refund before the timeout is rejected.
    env.ledger().with_mut(|l| l.timestamp = 999);
    assert_eq!(
        client.try_refund_unreleased_milestones(&escrow_id),
        Err(Ok(EscrowError::UnlockTimeNotReached))
    );

    env.ledger().with_mut(|l| l.timestamp = 1_000);
    client.refund_unreleased_milestones(&escrow_id);

    assert_eq!(token_client.balance(&payer), 17_000);
    assert_eq!(token_client.balance(&contract_id), 0);
    assert_eq!(client.get_escrow(&escrow_id).status, EscrowStatus::Refunded);

    let stored = client.get_escrow_milestones(&escrow_id);
    assert_eq!(stored.get(0).unwrap().status, MilestoneStatus::Refunded);
    assert_eq!(stored.get(1).unwrap().status, MilestoneStatus::Approved);
    assert_eq!(stored.get(2).unwrap().status, MilestoneStatus::Refunded);

    // Nothing remains to refund.
    assert_eq!(
        client.try_refund_unreleased_milestones(&escrow_id),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_milestone_allocation_validation() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, _, admin, treasury, payer, beneficiary, _, token_client, _) =
        setup_test_env(&env, 20_000);
    client.init(&admin, &treasury, &0);

    let hash = BytesN::from_array(&env, &[83u8; 32]);

    // Mismatched total.
    assert_eq!(
        client.try_create_escrow_with_milestones(
            &payer,
            &beneficiary,
            &token_client.address,
            &10_000,
            &hash,
            &1_000,
            &vec![&env, milestone(&env, 4_000, 1), milestone(&env, 5_000, 2)],
        ),
        Err(Ok(EscrowError::InvalidMilestoneAllocation))
    );

    // Empty milestones.
    assert_eq!(
        client.try_create_escrow_with_milestones(
            &payer,
            &beneficiary,
            &token_client.address,
            &10_000,
            &hash,
            &1_000,
            &Vec::<Milestone>::new(&env),
        ),
        Err(Ok(EscrowError::InvalidMilestoneAllocation))
    );

    // Non-positive tranche.
    assert_eq!(
        client.try_create_escrow_with_milestones(
            &payer,
            &beneficiary,
            &token_client.address,
            &10_000,
            &hash,
            &1_000,
            &vec![&env, milestone(&env, 10_000, 1), milestone(&env, 0, 2)],
        ),
        Err(Ok(EscrowError::InvalidMilestoneAllocation))
    );

    // Out-of-range index on a valid escrow.
    let escrow_id = client.create_escrow_with_milestones(
        &payer,
        &beneficiary,
        &token_client.address,
        &10_000,
        &hash,
        &1_000,
        &vec![&env, milestone(&env, 10_000, 1)],
    );
    assert_eq!(
        client.try_release_milestone(&escrow_id, &5),
        Err(Ok(EscrowError::MilestoneNotFound))
    );

    // Regular escrow has no milestones.
    let regular_id = client.create_escrow(
        &payer,
        &beneficiary,
        &token_client.address,
        &5_000,
        &hash,
        &1_000,
    );
    assert_eq!(
        client.try_get_escrow_milestones(&regular_id),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
    assert_eq!(
        client.try_release_milestone(&regular_id, &0),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
}
