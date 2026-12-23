#![allow(clippy::module_inception)]
#[cfg(test)]
mod test {
    use crate::{
        DataKey, RecurringDepositContract, RecurringDepositContractClient, MAX_PERIOD_LEDGERS,
        MAX_PERIOD_SECS, TTL_EXTEND_TO,
    };
    use nester_common::ContractError as Error;
    use nester_test_utils::harness::NesterHarness;
    use soroban_sdk::testutils::storage::{Instance as _, Persistent as _};
    use soroban_sdk::token::TokenClient;
    use soroban_sdk::{testutils::Address as _, testutils::Ledger as _, Address, Env, InvokeError};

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
    // Storage TTL (issue #1858)
    // -----------------------------------------------------------------------

    const DAY_SECS: u64 = 86_400;
    const LEDGERS_PER_DAY: u32 = 17_280; // 5 s ledgers

    /// TTLs (ledgers left) of the mandate entry, the user's mandate index and
    /// the contract instance.
    fn ttls(env: &Env, contract_id: &Address, user: &Address, mandate_id: u64) -> (u32, u32, u32) {
        env.as_contract(contract_id, || {
            let p = env.storage().persistent();
            (
                p.get_ttl(&DataKey::Mandate(mandate_id)),
                p.get_ttl(&DataKey::UserMandates(user.clone())),
                env.storage().instance().get_ttl(),
            )
        })
    }

    /// Advance ledger sequence and time by `days`, in 5-day steps. At each
    /// step the token contract is read for `user` and `vault` so the token's
    /// own entries stay live; the recurring-deposit contract is not touched.
    fn advance_days_keeping_token_live(
        env: &Env,
        token: &Address,
        user: &Address,
        vault: &Address,
        days: u32,
    ) {
        let token_client = TokenClient::new(env, token);
        let mut left = days;
        while left > 0 {
            let step = left.min(5);
            env.ledger().with_mut(|li| {
                li.sequence_number += step * LEDGERS_PER_DAY;
                li.timestamp += step as u64 * DAY_SECS;
            });
            token_client.balance(user);
            token_client.balance(vault);
            left -= step;
        }
    }

    #[test]
    fn test_create_extends_mandate_index_and_instance_ttl() {
        let (env, contract_id, client) = setup_contract();
        env.budget().reset_unlimited();
        let user = Address::generate(&env);
        let id = client.create_mandate(
            &user,
            &Address::generate(&env),
            &Address::generate(&env),
            &1000i128,
            &(30 * DAY_SECS),
            &1000u64,
            &(1000 + 2 * MAX_PERIOD_SECS),
            &100_000i128,
        );

        // Default test network: max_entry_ttl 6,312,000 ledgers, so entries
        // are clamped there, still above one year of ledgers.
        let (m, idx, inst) = ttls(&env, &contract_id, &user, id);
        for ttl in [m, idx, inst] {
            assert!(ttl >= MAX_PERIOD_LEDGERS, "ttl {ttl} below one year");
        }
    }

    #[test]
    fn test_monthly_mandate_executes_after_gap_beyond_default_ttl() {
        let (harness, contract_id, client) = setup_with_harness();
        let env = &harness.env;
        env.budget().reset_unlimited();
        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();
        harness.mint_deposit_tokens(&user, 100_000);

        let start = env.ledger().timestamp();
        let id = client.create_mandate(
            &user,
            &vault,
            &token,
            &1000i128,
            &(30 * DAY_SECS),
            &start,
            &(start + MAX_PERIOD_SECS),
            &100_000i128,
        );
        client.execute_mandate(&user, &user, &id);

        // 61 days is ~1M ledgers, far past the 4,096-ledger minimum TTL an
        // entry gets when it is written without an extension.
        advance_days_keeping_token_live(env, &token, &user, &vault, 61);
        client.execute_mandate(&user, &user, &id);
        assert_eq!(client.get_mandate(&id).total_drawn, 2000);
        assert_eq!(client.get_user_mandates(&user).len(), 1);

        let (m, idx, inst) = ttls(env, &contract_id, &user, id);
        for ttl in [m, idx, inst] {
            assert!(ttl >= MAX_PERIOD_LEDGERS);
        }
    }

    #[test]
    fn test_yearly_mandate_survives_13_month_gap() {
        let (harness, contract_id, client) = setup_with_harness();
        let env = &harness.env;
        env.budget().reset_unlimited();
        // A network whose max_entry_ttl allows the full TTL_EXTEND_TO.
        env.ledger()
            .with_mut(|li| li.max_entry_ttl = TTL_EXTEND_TO + 1);
        let user = harness.create_user();
        let vault = harness.vault_id.clone();
        let token = harness.deposit_token_id.clone();
        harness.mint_deposit_tokens(&user, 100_000);

        let start = env.ledger().timestamp();
        let id = client.create_mandate(
            &user,
            &vault,
            &token,
            &1000i128,
            &MAX_PERIOD_SECS,
            &start,
            &(start + 3 * MAX_PERIOD_SECS),
            &100_000i128,
        );
        client.execute_mandate(&user, &user, &id);
        let (m, _, _) = ttls(env, &contract_id, &user, id);
        assert_eq!(m, TTL_EXTEND_TO);

        // 13 months (390 days) without touching the contract.
        advance_days_keeping_token_live(env, &token, &user, &vault, 390);
        client.execute_mandate(&user, &user, &id);
        assert_eq!(client.get_mandate(&id).total_drawn, 2000);
        assert_eq!(
            client.next_execution_at(&user, &id),
            start + 2 * MAX_PERIOD_SECS
        );
    }

    #[test]
    fn test_reads_and_state_changes_renew_ttl() {
        let (env, contract_id, client) = setup_contract();
        env.budget().reset_unlimited();
        let user = Address::generate(&env);
        let id = client.create_mandate(
            &user,
            &Address::generate(&env),
            &Address::generate(&env),
            &1000i128,
            &(30 * DAY_SECS),
            &1000u64,
            &(1000 + 2 * MAX_PERIOD_SECS),
            &100_000i128,
        );
        let (full, _, _) = ttls(&env, &contract_id, &user, id);

        let age = |days: u32| {
            env.ledger()
                .with_mut(|li| li.sequence_number += days * LEDGERS_PER_DAY);
        };

        age(10);
        client.get_mandate(&id);
        assert_eq!(ttls(&env, &contract_id, &user, id).0, full);

        age(10);
        client.next_execution_at(&user, &id);
        assert_eq!(ttls(&env, &contract_id, &user, id).0, full);

        age(10);
        client.get_user_mandates(&user);
        assert_eq!(ttls(&env, &contract_id, &user, id).1, full);

        age(10);
        client.pause_mandate(&user, &id, &true);
        assert_eq!(ttls(&env, &contract_id, &user, id), (full, full, full));

        age(10);
        client.resume_mandate(&user, &id);
        assert_eq!(ttls(&env, &contract_id, &user, id), (full, full, full));

        age(10);
        client.cancel_mandate(&user, &id);
        let (m, _, inst) = ttls(&env, &contract_id, &user, id);
        assert_eq!((m, inst), (full, full));
    }

    #[test]
    fn test_extend_mandate_ttl_is_permissionless_keeper_renewal() {
        let (env, contract_id, client) = setup_contract();
        env.budget().reset_unlimited();
        // A network whose max_entry_ttl (~60 days) is shorter than a year.
        let max_ttl = 60 * LEDGERS_PER_DAY;
        env.ledger().with_mut(|li| li.max_entry_ttl = max_ttl);
        let user = Address::generate(&env);
        let id = client.create_mandate(
            &user,
            &Address::generate(&env),
            &Address::generate(&env),
            &1000i128,
            &MAX_PERIOD_SECS,
            &1000u64,
            &(1000 + 2 * MAX_PERIOD_SECS),
            &100_000i128,
        );
        // Clamped to the network maximum.
        let (m, idx, _) = ttls(&env, &contract_id, &user, id);
        assert_eq!((m, idx), (max_ttl - 1, max_ttl - 1));

        // 50 days later only 10 days are left; any caller can renew.
        env.ledger()
            .with_mut(|li| li.sequence_number += 50 * LEDGERS_PER_DAY);
        let (m, idx, _) = ttls(&env, &contract_id, &user, id);
        assert_eq!(
            (m, idx),
            (10 * LEDGERS_PER_DAY - 1, 10 * LEDGERS_PER_DAY - 1)
        );
        env.set_auths(&[]);
        client.extend_mandate_ttl(&id);
        let (m, idx, inst) = ttls(&env, &contract_id, &user, id);
        assert_eq!((m, idx), (max_ttl - 1, max_ttl - 1));
        assert!(inst >= max_ttl - 1);
        assert!(client.try_extend_mandate_ttl(&999).is_err());
    }
}
