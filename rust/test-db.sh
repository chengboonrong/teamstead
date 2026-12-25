#!/bin/sh
# Run ignored Rust DB tests on a new database. The recording project must already be marked.
set -eu
cd "$(dirname "$0")/app"
sh ../recording/db.sh check
: "${ADMIN_DATABASE_URL:?Set the recording admin URL}" "${DATABASE_URL:?Set the recording application URL}"
for url in "$ADMIN_DATABASE_URL" "$DATABASE_URL"; do
  case "$url" in
    postgresql://*@localhost:"$RECORDING_POSTGRES_PORT"/hr_leave|postgresql://*@127.0.0.1:"$RECORDING_POSTGRES_PORT"/hr_leave) ;;
    *) echo "Expected both recording URLs on the selected local port" >&2; exit 2 ;;
  esac
done

parent=$ADMIN_DATABASE_URL
name=foundation_$(openssl rand -hex 16)
createdb --maintenance-db "$parent" "$name"
trap 'dropdb --maintenance-db "$parent" "$name"' EXIT
psql "$parent" -X -v ON_ERROR_STOP=1 -c "COMMENT ON DATABASE $name IS 'hr-leave-disposable-test'"
export ADMIN_DATABASE_URL="${parent%/*}/$name"
export DATABASE_URL="${DATABASE_URL%/*}/$name"

# Tests share the child database. Serialize schema and fixture setup.
output=$(cargo test --locked -- --ignored --skip against_python --test-threads=1) || { echo "$output"; exit 1; }
printf '%s\n' "$output"

# Cargo succeeds on an empty or partial selection. Require each DB regression.
for test in \
  audit_tests::each_handled_operation_has_one_sanitized_audit_event \
  stopped_pair_restore_rejects_corruption_and_old_credentials \
  admin_routes::identity_tests::verified_email_change_invalidates_every_old_credential \
  admin_routes::identity_tests::concurrent_last_admin_removals \
  domain::service::tests::concurrent_previews_reserve_one_employee_day_once \
  domain::service::tests::submit_rejects_changed_terms_without_a_hold \
  admin::tests::balances::csv_review_expires_while_waiting_for_balance \
  admin::tests::balances::csv_review_is_bound_to_payload_and_prior_balance \
  admin::tests::balances::omitted_used_preserves_approved_days_through_cancel \
  admin::tests::corrections::approved_correction_cannot_exceed_calendar_days \
  admin::tests::queue::hr_queue_can_decide_only_eligible_rows \
  admin::tests::pages::sensitive_changes_need_a_confirmed_preview \
  admin::tests::pages::only_hr_opens_an_uploaded_document \
  admin::tests::pages::the_queue_starts_with_waiting_requests \
  admin::tests::pages::renaming_a_leave_type_keeps_its_document_rule \
  domain::service::tools::writes::tests::stranded_submission_is_flagged_to_hr_once \
  reconcile_job::tests::unsafe_directory_batches_abort_with_one_alert \
  reconcile_job::tests::reconcile_cannot_resurrect_terminated_manager \
  reconcile_job::tests::directory_keeps_last_hr_admin_signed_out \
  reconcile_job::tests::failed_cycle_still_alerts_committed_teams \
  admin::tests::stranded::manual_suspension_flags_team_and_unassignment_notifies_hr \
  admin::tests::balances::legacy_bad_balances_need_repair_and_validate_after_it \
  admin::tests::publication::superseding_roster_blocks_publication_without_locking_employee \
  admin::tests::publication::swapped_pdfs_cannot_be_confirmed \
  admin::tests::publication::second_pdf_failure_preserves_published_batch \
  admin::tests::publication::concurrent_same_bytes_new_pay_date_is_rejected \
  front_door::tests::mcp_origin_and_peer_audit \
  oauth_routes::grant_tests::code_reuse_is_scoped_to_one_verified_grant \
  oauth_routes::consent_tests::google_callback_requires_bound_consent_before_code \
  oauth_routes::tests::production_login_quota_reads_sessions_without_audit_or_updates \
  quota::tests::only_verified_grants_charge_public_clients
do
  if ! printf '%s\n' "$output" | grep -Fxq "test $test ... ok"; then
    echo "Missing passing DB test: $test" >&2
    exit 1
  fi
done
