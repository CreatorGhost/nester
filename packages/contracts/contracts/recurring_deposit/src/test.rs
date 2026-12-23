#![allow(clippy::module_inception)]
#[cfg(test)]
mod test {
    use crate::{
        DataKey, Mandate, MandatePausedEventData, MandateV0, RecurringDepositContract,
        RecurringDepositContractClient, MAX_CATCH_UP_PERIODS, SCHEMA_VERSION,
    };
    use nester_common::ContractError as Error;
    use nester_test_utils::harness::NesterHarness;
    use soroban_sdk::{
        testutils::Address as _, testutils::Events as _, testutils::Ledger as _, Address, Env,
        InvokeError, TryIntoVal,
    };

    fn setup_contract() -> (Env, Address, RecurringDepositContractClient<'static>) {
        let env = Env::default();
        env.ledger().set_timestamp(1000);
        env.mock_all_auths_allowing_non_root_auth();
        let contract_id = env.register_contract(None, RecurringDepositContract);
        let client = RecurringDepositContractClient::new(&env, &contract_id);
        let admin = Address::generate(&env);

        client.initialize(&admin);

        (env, contract_id, client)
    }

    fn setup_with_harness() -> (
        NesterHarness,
        Address,
        RecurringDepositContractClient<'static>,
    ) {
        let harness = NesterHarness::setup();
        harness.env.ledger().set_timestamp(1000);
        harness.env.mock_all_auths_allowing_non_root_auth();
        let contract_id = harness
            .env
            .register_contract(None, RecurringDepositContract);
        let client = RecurringDepositContractClient::new(&harness.env, &contract_id);

        let admin = Address::generate(&harness.env);
        client.initialize(&admin);

        (harness, contract_id, client)
    }

    fn advance_time(env: &Env, seconds: u64) {
        env.ledger()
            .set_timestamp(env.ledger().timestamp() + seconds);
    }

    fn contract_err_u64(
        err: Error,
    ) -> Result<Result<u64, soroban_sdk::Error>, Result<soroban_sdk::Error, InvokeError>> {
        Err(Ok(soroban_sdk::Error::from_contract_error(err as u32)))
    }

    fn contract_err_void(
        err: Error,
    ) -> Result<Result<(), soroban_sdk::ConversionError>, Result<soroban_sdk::Error, InvokeError>>
    {
        Err(Ok(soroban_sdk::Error::from_contract_error(err as u32)))
    }

    #[test]
    fn test_create_mandate() {
        let (env, _contract_id, client) = setup_contract();
        let user = Address::generate(&env);
        let vault = Address::generate(&env);
        let token = Address::generate(&env);

        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,                                    // amount_per_period
            &(7 * 24 * 3600u64),                           // weekly (period_secs)
            &env.ledger().timestamp(),                     // start_at
            &(env.ledger().timestamp() + 365 * 24 * 3600), // expires_at (1 year)
            &(52 * 10000i128),                             // max_total (52 weeks worth)
        );

        assert_eq!(mandate_id, 1);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.user, user);
        assert_eq!(mandate.vault, vault);
        assert_eq!(mandate.amount_per_period, 10000);
        assert_eq!(mandate.period_secs, 7 * 24 * 3600);
        assert_eq!(mandate.total_drawn, 0);
        assert!(mandate.is_active);
        assert!(!mandate.is_paused);
    }

    #[test]
    fn test_execute_mandate_timing() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        harness.mint_deposit_tokens(&user, 100000);

        let start_time = env.ledger().timestamp() + 3600; // 1 hour from now
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64, // 1 hour period
            &start_time,
            &(start_time + 10 * 3600), // 10 hours total
            &100000i128,
        );

        let caller = Address::generate(env);

        // Should fail before start time
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));

        // Advance to start time
        env.ledger().set_timestamp(start_time);

        // Should work at start time
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.total_drawn, 10000);
        assert_eq!(mandate.last_executed_at, start_time);

        // Should not work immediately after
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));

        // Advance time by one period
        advance_time(env, 3600);

        // Should work after period passes
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.total_drawn, 20000);
        assert_eq!(mandate.last_executed_at, start_time + 3600);
    }

    #[test]
    fn test_catch_up_semantics() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        harness.mint_deposit_tokens(&user, 100000);

        let start_time = env.ledger().timestamp();
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64, // 1 hour period
            &start_time,
            &(start_time + 10 * 3600),
            &100000i128,
        );

        let caller = Address::generate(env);

        // Execute first time
        client.execute_mandate(&caller, &user, &mandate_id);

        // Skip 3 periods (3 hours)
        advance_time(env, 3 * 3600);

        // Execute second time - should only advance by one period
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.last_executed_at, start_time + 3600); // Only one period advanced

        // Can execute again after one more period
        advance_time(env, 3600);
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.last_executed_at, start_time + 2 * 3600); // Another period advanced
    }

    #[test]
    fn test_mandate_pause_resume() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        harness.mint_deposit_tokens(&user, 100000);

        let start_time = env.ledger().timestamp();
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 10 * 3600),
            &100000i128,
        );

        let caller = Address::generate(env);

        // Pause mandate
        client.pause_mandate(&user, &mandate_id, &true);

        let mandate = client.get_mandate(&mandate_id);
        assert!(mandate.is_paused);

        // Should fail when paused
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert_eq!(result, contract_err_void(Error::InvalidOperation));

        // Resume mandate
        client.resume_mandate(&user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert!(!mandate.is_paused);

        // Should work when resumed
        client.execute_mandate(&caller, &user, &mandate_id);
    }

    #[test]
    fn test_mandate_cancel() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        let start_time = env.ledger().timestamp();
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 10 * 3600),
            &100000i128,
        );

        let caller = Address::generate(env);

        // Cancel mandate
        client.cancel_mandate(&user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert!(!mandate.is_active);

        // Should fail when cancelled
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert_eq!(result, contract_err_void(Error::InvalidOperation));
    }

    #[test]
    fn test_mandate_limits() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        harness.mint_deposit_tokens(&user, 50000); // Less than max_total

        let start_time = env.ledger().timestamp();
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &30000i128, // Large amount per period
            &3600u64,
            &start_time,
            &(start_time + 10 * 3600),
            &50000i128, // max_total
        );

        let caller = Address::generate(env);

        // First execution should work
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.total_drawn, 30000);

        // Second execution should fail due to max_total limit
        advance_time(env, 3600);
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert_eq!(result, contract_err_void(Error::BudgetExhausted));
    }

    #[test]
    fn test_insufficient_balance() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;

        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();

        // Don't fund the user - should have insufficient balance

        let start_time = env.ledger().timestamp();
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 10 * 3600),
            &100000i128,
        );

        let caller = Address::generate(env);

        // Should fail due to insufficient balance but not deactivate mandate
        let result = client.try_execute_mandate(&caller, &user, &mandate_id);
        assert!(result.is_err()); // InsufficientBalance from token contract

        let mandate = client.get_mandate(&mandate_id);
        assert!(mandate.is_active); // Mandate should still be active

        // Fund user and try again
        harness.mint_deposit_tokens(&user, 100000);

        // Should work now
        client.execute_mandate(&caller, &user, &mandate_id);

        let mandate = client.get_mandate(&mandate_id);
        assert_eq!(mandate.total_drawn, 10000);
    }

    #[test]
    fn test_next_execution_at() {
        let (env, _contract_id, client) = setup_contract();
        let user = Address::generate(&env);
        let vault = Address::generate(&env);
        let token = Address::generate(&env);

        let start_time = env.ledger().timestamp() + 3600; // 1 hour from now
        let mandate_id = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 10 * 3600),
            &100000i128,
        );

        // Before start time, should return start_time
        let next = client.next_execution_at(&user, &mandate_id);
        assert_eq!(next, start_time);

        // Pause mandate - should return 0
        client.pause_mandate(&user, &mandate_id, &true);
        let next = client.next_execution_at(&user, &mandate_id);
        assert_eq!(next, 0);

        // Resume and advance to start time
        client.resume_mandate(&user, &mandate_id);
        env.ledger().set_timestamp(start_time);

        let next = client.next_execution_at(&user, &mandate_id);
        assert_eq!(next, start_time);
    }

    #[test]
    fn test_user_mandates_list() {
        let (env, _contract_id, client) = setup_contract();
        let user = Address::generate(&env);
        let vault = Address::generate(&env);
        let token = Address::generate(&env);

        let start_time = env.ledger().timestamp();

        // Create multiple mandates
        let mandate1 = client.create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 3600),
            &50000i128,
        );

        let mandate2 = client.create_mandate(
            &user,
            &vault,
            &token,
            &5000i128,
            &7200u64,
            &start_time,
            &(start_time + 7200),
            &25000i128,
        );

        let user_mandates = client.get_user_mandates(&user);
        assert_eq!(user_mandates.len(), 2);
        assert!(user_mandates.contains(mandate1));
        assert!(user_mandates.contains(mandate2));

        // Cancel one mandate
        client.cancel_mandate(&user, &mandate1);

        let user_mandates = client.get_user_mandates(&user);
        assert_eq!(user_mandates.len(), 1);
        assert_eq!(user_mandates.get(0).unwrap(), mandate2);
    }

    #[test]
    fn test_input_validation() {
        let (env, _contract_id, client) = setup_contract();
        let user = Address::generate(&env);
        let vault = Address::generate(&env);
        let token = Address::generate(&env);

        let start_time = env.ledger().timestamp();

        // Test invalid amount
        let result = client.try_create_mandate(
            &user,
            &vault,
            &token,
            &0i128,
            &3600u64,
            &start_time,
            &(start_time + 3600),
            &50000i128,
        );
        assert_eq!(result, contract_err_u64(Error::InvalidAmount));

        // Test invalid period (too short)
        let result = client.try_create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &1800u64, // 30 minutes
            &start_time,
            &(start_time + 3600),
            &50000i128,
        );
        assert_eq!(result, contract_err_u64(Error::InvalidAmount));

        // Test invalid expiry (before start)
        let result = client.try_create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time - 1),
            &50000i128,
        );
        assert_eq!(result, contract_err_u64(Error::InvalidAmount));

        // Test invalid max_total (less than amount_per_period)
        let result = client.try_create_mandate(
            &user,
            &vault,
            &token,
            &10000i128,
            &3600u64,
            &start_time,
            &(start_time + 3600),
            &5000i128,
        );
        assert_eq!(result, contract_err_u64(Error::InvalidAmount));
    }
    // -----------------------------------------------------------------------
    // #1856: pause/resume must not let the keeper draw the paused periods;
    // first run anchored to start_at; keeper catch-up capped.
    // -----------------------------------------------------------------------

    const WEEK: u64 = 7 * 24 * 3600;
    const HOUR: u64 = 3600;

    fn funded_mandate(
        harness: &NesterHarness,
        client: &RecurringDepositContractClient<'static>,
        user: &Address,
        period_secs: u64,
        start_at: u64,
        lifetime: u64,
    ) -> u64 {
        harness.mint_deposit_tokens(user, 10_000_000);
        client.create_mandate(
            user,
            &harness.vault_id,
            &harness.deposit_token_id,
            &100i128,
            &period_secs,
            &start_at,
            &(start_at + lifetime),
            &1_000_000i128,
        )
    }

    #[test]
    fn test_resume_skips_periods_missed_while_paused() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let t0 = env.ledger().timestamp();
        let id = funded_mandate(&harness, &client, &user, WEEK, t0, 52 * WEEK);

        client.execute_mandate(&caller, &user, &id);

        client.pause_mandate(&user, &id, &true);
        assert_eq!(client.get_mandate(&id).paused_at, t0);
        advance_time(env, 70 * 24 * 3600);
        client.pause_mandate(&user, &id, &false);

        // Exactly one draw right after resume; the 9 paused weeks are skipped.
        client.execute_mandate(&caller, &user, &id);
        let result = client.try_execute_mandate(&caller, &user, &id);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));

        let mandate = client.get_mandate(&id);
        assert_eq!(mandate.total_drawn, 200);
        assert_eq!(mandate.last_executed_at, t0 + 10 * WEEK);
        assert_eq!(client.next_execution_at(&user, &id), t0 + 11 * WEEK);
    }

    #[test]
    fn test_resume_mid_period_waits_for_next_slot() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let t0 = env.ledger().timestamp();
        let id = funded_mandate(&harness, &client, &user, WEEK, t0, 52 * WEEK);

        client.execute_mandate(&caller, &user, &id);
        client.pause_mandate(&user, &id, &true);
        advance_time(env, 3 * WEEK + 2 * 24 * 3600);
        client.resume_mandate(&user, &id);

        // Resumed 2 days into week 3: nothing is due until week 4.
        let result = client.try_execute_mandate(&caller, &user, &id);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));
        assert_eq!(client.next_execution_at(&user, &id), t0 + 4 * WEEK);

        env.ledger().set_timestamp(t0 + 4 * WEEK);
        client.execute_mandate(&caller, &user, &id);
        assert_eq!(client.get_mandate(&id).total_drawn, 200);
    }

    #[test]
    fn test_resume_event_carries_next_execution_at() {
        let (harness, contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let t0 = env.ledger().timestamp();
        let id = funded_mandate(&harness, &client, &user, WEEK, t0, 52 * WEEK);
        client.execute_mandate(&caller, &user, &id);

        client.pause_mandate(&user, &id, &true);
        let (emitter, _topics, data) = env.events().all().last().unwrap();
        assert_eq!(emitter, contract_id);
        let paused: MandatePausedEventData = data.try_into_val(env).unwrap();
        assert!(paused.paused);
        assert_eq!(paused.next_execution_at, 0);

        advance_time(env, 5 * WEEK + 1);
        client.resume_mandate(&user, &id);
        let (_emitter, _topics, data) = env.events().all().last().unwrap();
        let resumed: MandatePausedEventData = data.try_into_val(env).unwrap();
        assert!(!resumed.paused);
        assert_eq!(resumed.next_execution_at, t0 + 6 * WEEK);
        assert_eq!(
            resumed.next_execution_at,
            client.next_execution_at(&user, &id)
        );
    }

    #[test]
    fn test_keeper_catch_up_is_capped() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let t0 = env.ledger().timestamp();
        let id = funded_mandate(&harness, &client, &user, HOUR, t0, 100 * HOUR);

        client.execute_mandate(&caller, &user, &id);

        // Keeper is 10 periods late: the due slot plus MAX_CATCH_UP_PERIODS.
        advance_time(env, 10 * HOUR);
        for _ in 0..(1 + MAX_CATCH_UP_PERIODS) {
            client.execute_mandate(&caller, &user, &id);
        }
        let result = client.try_execute_mandate(&caller, &user, &id);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));

        let mandate = client.get_mandate(&id);
        assert_eq!(
            mandate.total_drawn,
            100 * (2 + MAX_CATCH_UP_PERIODS as i128)
        );
        assert_eq!(mandate.last_executed_at, t0 + 10 * HOUR);
        assert_eq!(client.next_execution_at(&user, &id), t0 + 11 * HOUR);
    }

    #[test]
    fn test_first_execution_anchored_to_start_at() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let start = env.ledger().timestamp() + HOUR;
        let id = funded_mandate(&harness, &client, &user, HOUR, start, 10 * HOUR);

        // First run is 40 minutes late; the schedule must not drift.
        env.ledger().set_timestamp(start + 40 * 60);
        client.execute_mandate(&caller, &user, &id);
        assert_eq!(client.get_mandate(&id).last_executed_at, start);
        assert_eq!(client.next_execution_at(&user, &id), start + HOUR);

        env.ledger().set_timestamp(start + HOUR);
        client.execute_mandate(&caller, &user, &id);
        assert_eq!(client.get_mandate(&id).last_executed_at, start + HOUR);
    }

    #[test]
    fn test_on_time_cadence_unchanged() {
        let (harness, _contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        let t0 = env.ledger().timestamp();
        let id = funded_mandate(&harness, &client, &user, HOUR, t0, 10 * HOUR);

        for k in 0..5u64 {
            env.ledger().set_timestamp(t0 + k * HOUR);
            client.execute_mandate(&caller, &user, &id);
            assert_eq!(client.get_mandate(&id).last_executed_at, t0 + k * HOUR);
            let result = client.try_execute_mandate(&caller, &user, &id);
            assert_eq!(result, contract_err_void(Error::TimelockNotReady));
        }
        assert_eq!(client.get_mandate(&id).total_drawn, 500);
    }

    #[test]
    fn test_pre_upgrade_mandate_is_read_and_upgraded() {
        let (harness, contract_id, client) = setup_with_harness();
        let env = &harness.env;
        let user = harness.create_user();
        let caller = Address::generate(env);
        harness.mint_deposit_tokens(&user, 10_000_000);
        let t0 = env.ledger().timestamp();

        // A mandate as stored by the previous WASM (no paused_at field).
        let legacy = MandateV0 {
            user: user.clone(),
            vault: harness.vault_id.clone(),
            token: harness.deposit_token_id.clone(),
            amount_per_period: 100,
            period_secs: WEEK,
            start_at: t0,
            expires_at: t0 + 52 * WEEK,
            max_total: 1_000_000,
            last_executed_at: t0,
            total_drawn: 100,
            is_active: true,
            is_paused: true,
        };
        env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .set(&DataKey::Mandate(7), &legacy);
        });

        let mandate = client.get_mandate(&7);
        assert_eq!(mandate.paused_at, 0);
        assert!(mandate.is_paused);

        // Paused under the old code for 10 weeks, resumed under the new one.
        advance_time(env, 10 * WEEK);
        client.resume_mandate(&user, &7);
        client.execute_mandate(&caller, &user, &7);
        let result = client.try_execute_mandate(&caller, &user, &7);
        assert_eq!(result, contract_err_void(Error::TimelockNotReady));

        // Written back in the new layout.
        let stored: Mandate = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::Mandate(7))
                .unwrap()
        });
        assert_eq!(stored.total_drawn, 200);
    }

    #[test]
    fn test_schema_version_and_migrate() {
        let (env, contract_id, client) = setup_contract();
        assert_eq!(client.get_schema_version(), SCHEMA_VERSION);

        // A contract initialised by the previous WASM never set a version.
        env.as_contract(&contract_id, || {
            nester_common::upgrade::Upgrade::set_schema_version(&env, 0);
        });
        assert_eq!(client.get_schema_version(), 0);
        assert_eq!(client.migrate(), SCHEMA_VERSION);
        assert_eq!(client.migrate(), SCHEMA_VERSION);
        assert_eq!(client.get_schema_version(), SCHEMA_VERSION);
    }
}
