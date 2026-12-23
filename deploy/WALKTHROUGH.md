# Acceptance walkthrough

Run this two-hour check on an isolated deployment with the production profile
after [readiness](README.md#gateway-contract) passes. Use only the synthetic accounts
and files below. Record pass or fail for every step. If a result differs, stop that
section and report the step number privately to the operator.

## Before you start

IT creates six Workspace test accounts and gives each tester one. HR enters these IDs and names exactly, with the addresses from IT. Notices arrive in the testers' own mailboxes. Their subjects start with the text quoted below, and dates or a request ID may follow.

| Tester | Employee ID | Name | Department | Manager |
|---|---|---|---|---|
| HR1 | `demo-hr1` | Hana Rahim | HR | none |
| HR2 | `demo-hr2` | Farid Ismail | HR | none |
| MGR | `demo-mgr` | Mei Ling Tan | Engineering | none |
| EMP1 | `demo-emp1` | Arjun Nair | Engineering | `demo-mgr` |
| EMP2 | `demo-emp2` | Siti Aminah | Engineering | `demo-mgr` |
| EMP3 | `demo-emp3` | Wei Jie Lim | Engineering | `demo-mgr` |

The operator (OPS) makes the kit on any machine with Python 3:

```sh
python3 deploy/synthetic.py ~/walkthrough-kit --year 2027 --period 2027-01
```

`--year` is the balance year and `--period` the payslip month. The kit's `dates.txt` lists six leave dates, D1 to D6, in that year, and the pay date. If a public holiday falls on one of them, make a new kit in another folder with `--start` set to a later Monday. OPS shares `dates.txt` with every tester, gives HR1 `balances.csv`, `balances-error.csv` and the three ZIPs, gives both HR admins `balances-hr1.csv`, gives EMP2 `medical-certificate.pdf` and gives payroll (PAY) both rosters. Rosters travel from PAY to OPS only, never through HR.

During provisioning, OPS creates HR1 once as the [first admin](OPERATIONS.md#first-admin) and [enrols](OPERATIONS.md#enrol-google-identities) HR1's Google identity. Once enrolled, every tester, HR1 included, connects Claude or ChatGPT as in [Connect to Teamstead](ONBOARDING.md). In chat, check each preview and confirm within ten minutes. Section 7 terminates MGR, which is permanent, and IDs are never reused. Run the sections in order and only once.

## 1. Set up

| Step | Who | Do | Expect |
|---|---|---|---|
| 1.1 | HR1 | Sign in at `https://<host>/admin`. | HR Admin Dashboard, signed in as Hana Rahim. |
| 1.2 | HR1 | Under Leave Types add `ANNUAL` Annual Leave, `SICK` Sick Leave, `HOSPITALISATION` Hospitalisation Leave, `COMPASSIONATE` Compassionate Leave and `UNPAID` Unpaid Leave, each with the chat label `Leave`. Tick Requires a document for sick, hospitalisation and compassionate leave. | Five rows. |
| 1.3 | HR1 | Under Holidays add D4 as `Walkthrough Day`. | Listed. |
| 1.4 | HR1 | Under Employees create HR2 and MGR, then EMP1 to EMP3. On demo-hr2 open Manage, select Review giving HR access, then Give HR access. | Six employees. HR Admin is Yes for HR1 and HR2. |
| 1.5 | OPS | [Enrol](OPERATIONS.md#enrol-google-identities) the five new accounts. | `INSERT 0 1` for each. |
| 1.6 | HR2, EMP1 | Sign in at `/admin`. | HR2 sees the dashboard. EMP1 is refused. |
| 1.7 | HR1 | Under Balances, Review CSV with `balances-error.csv`. | Import blocked: `Row 4: unknown employee_id 'demo-unknown'`. No rows applied. |
| 1.8 | HR1 | Review CSV with `balances.csv`. Choose the same file again and select Confirm import and replacements. | The review shows Total 25 · Matched 25 · Missing 1 (`demo-hr1`) and every row New. Receipt: Balances saved: 25. |
| 1.9 | HR1 | Review CSV with `balances-hr1.csv`. | Import blocked: `Row 2: HR admins cannot change their own leave balance. Ask another HR admin.` and the same for rows 3 to 6. No rows applied. |
| 1.10 | HR2 | Review CSV with `balances-hr1.csv`. Choose the same file again and select Confirm import and replacements. | The review shows Total 5 · Matched 5 · Missing 5 (the other accounts) and every row New. Receipt: Balances saved: 5. |

## 2. Publish payslips

| Step | Who | Do | Expect |
|---|---|---|---|
| 2.1 | PAY, OPS | PAY sends `roster-v1.csv` to OPS, who loads it as in [Load a payroll roster](OPERATIONS.md#load-a-payroll-roster). PAY sends HR1 the printed roster ID separately. | A roster ID. |
| 2.2 | HR1 | Under Payslips enter the period, the pay date and the roster ID, choose `payslips-v1.zip` and select Review ZIP. | Total 6 · Matched 6 · Missing 0 · Duplicates 0 · Replacements 0. Six rows Verified. |
| 2.3 | HR1 | Choose the same ZIP again within ten minutes and confirm. | Payslips published: 6 for the period. |
| 2.4 | EMP1 | Ask “Show my payslips for <year>” and open the link. | The PDF names demo-emp1 and says Version 1. |
| 2.5 | EMP2 | Open EMP1's link, then open it again signed out. | Signed in, EMP2 gets only their own payslip. Signed out, the link asks for sign-in. |

## 3. Apply and approve in chat

| Step | Who | Do | Expect |
|---|---|---|---|
| 3.1 | EMP1 | Ask “Show my leave balance for <year>”. | Annual Leave: entitled 18, used 2, remaining 16. |
| 3.2 | EMP1 | Apply for Annual Leave on D1. Check the preview, then confirm. | Preview: 1 working day, remaining 16 before and 15 after. Pending approval. MGR gets “Leave request submitted: Arjun Nair”. |
| 3.3 | EMP2 | Apply for Sick Leave on D2 and confirm. Open the upload link in a browser and upload `medical-certificate.pdf`. | Pending document, then “Document uploaded. Your leave request is now pending manager approval.” |
| 3.4 | EMP3 | Apply for Annual Leave from D3 to D5 and confirm. | 2 working days, because D4 is a holiday. |
| 3.5 | EMP3 | Apply for Annual Leave on D6, confirm, then ask to cancel it. | Cancelled. 1 day released. |
| 3.6 | MGR | Ask “List pending leave for my direct reports”. | Arjun Nair on D1, Siti Aminah on D2 and Wei Jie Lim from D3 to D5. Each shows only the chat label Leave. |
| 3.7 | MGR | Approve Arjun Nair and Siti Aminah. Reject Wei Jie Lim with the reason “Release week”. | Each employee gets “Leave request approved” or “Leave request rejected”. |
| 3.8 | MGR | Apply for Annual Leave on D2 and confirm. | HR1 and HR2 get “Leave request submitted: Mei Ling Tan”. |
| 3.9 | HR1 | Apply for Annual Leave on D5 in chat and confirm. | Only HR2 gets the notice. |

## 4. HR queue

| Step | Who | Do | Expect |
|---|---|---|---|
| 4.1 | HR1 | Open Leave Requests. | Mei Ling Tan's request comes first. Under Manage, Review approval and Review rejection appear only there. They never appear on your own request or on employees with a manager. |
| 4.2 | HR1 | On Mei Ling Tan's request open Manage, enter the note “Approved in walkthrough”, select Review approval, check the preview and select Confirm. | The preview says it moves 1.0 held days to used. The receipt shows Approved. MGR gets “Leave request approved”. |
| 4.3 | HR2 | Approve Hana Rahim's request the same way. | The receipt shows Approved. |
| 4.4 | EMP3 | Apply for Compassionate Leave on D1 and confirm. EMP3 hands the document to HR on paper. | Pending document. |
| 4.5 | HR1 | On that request open Manage, select Review document receipt, then Confirm. | The receipt shows Waiting for approval. MGR's pending list shows it as Leave, not Compassionate Leave. |
| 4.6 | HR1 | On Siti Aminah's sick leave select Open file. | The uploaded PDF opens. The Audit page shows `admin_open_leave_document` by HR1 with FILE_READ. |

## 5. Corrections

| Step | Who | Do | Expect |
|---|---|---|---|
| 5.1 | HR1 | On Arjun Nair's approved D1 request open Manage, enter New days 2 and the reason “Wrong days”, then select Review correction. | Cannot confirm: only a single-day request can switch between a full and a half day. |
| 5.2 | HR1 | Enter New days 0.5 and the reason “Half day only”, select Review correction and Confirm. | History shows CORRECTED by demo-hr1 with the reason. EMP1 gets “Leave request corrected by HR” and has used 2.5, remaining 15.5. |
| 5.3 | HR1 | On Siti Aminah's approved sick leave open Manage, enter the reason “Recorded in error”, select Review cancellation and Confirm. | The preview returns 1.0 days to the balance. EMP2 gets “Leave request cancelled by HR”. |

## 6. Failed payslip replacement

| Step | Who | Do | Expect |
|---|---|---|---|
| 6.1 | PAY, OPS | PAY reissues EMP1 and EMP2 and sends `roster-v2.csv` to OPS, who loads it. PAY sends HR1 the new ID. | A new roster ID. |
| 6.2 | HR1 | Review `payslips-v2-swapped.zip` with the new ID. | Cannot confirm: `demo-emp1: PDF digest mismatch` and `demo-emp2: PDF digest mismatch`. |
| 6.3 | HR1 | Review `payslips-v2.zip` with the old ID. | Cannot confirm: this is not the current payroll roster for the period. |
| 6.4 | EMP1 | Open the payslip link. | Still Version 1. |
| 6.5 | HR1 | Review `payslips-v2.zip` with the new ID, choose it again and confirm. | Replacements 6, with a new SHA-256 only for demo-emp1 and demo-emp2. Then Payslips published: 6 for the period. |
| 6.6 | EMP1 | Open the payslip link. | Version 2. |

## 7. Offboarding

| Step | Who | Do | Expect |
|---|---|---|---|
| 7.1 | EMP1, EMP3 | Each applies for Annual Leave on D6 and confirms. | Both pending with MGR. |
| 7.2 | HR1 | On demo-mgr open Manage, choose Terminated and select Review status change. Check the preview, then select Terminate permanently. | The preview says three active employees report to MGR. Then MGR shows Terminated and has no Manage button. HR1 and HR2 get “Team needs a new manager: demo-mgr”. |
| 7.3 | MGR | Ask for pending team leave, then sign in again. | Both are refused. |
| 7.4 | HR1 | Open Leave Requests. | EMP1's and EMP3's pending requests have no decision controls. |
| 7.5 | HR1 | On demo-emp1 open Manage, set Manager ID to `demo-hr2` and select Save profile. | HR2 gets “Leave requests reassigned to you: demo-emp1”, then lists pending team leave in chat and approves it. |
| 7.6 | HR1 | On demo-emp3 open Manage, clear Manager ID and select Save profile. | HR1 and HR2 get “Leave requests reassigned to you: demo-emp3”. EMP3's two requests now have decision controls. HR1 approves both. |
| 7.7 | HR1 | Set EMP2's Manager ID to `demo-hr2`. | Saved. Nobody reports to MGR. |

## 8. Audit and results

| Step | Who | Do | Expect |
|---|---|---|---|
| 8.1 | HR1 | Open `/admin/audit?limit=500`. | Every write above, including `bootstrap_hr_admin`, `load_payroll_roster`, `admin_import_balances_csv`, `admin_bulk_upload_payslips`, `decide_no_manager_request`, `admin_correct_approved_leave`, `admin_cancel_leave_request` and `set_employee_status`. Each names its actor, except the rows that OPS wrote with SQL. Sign-in starts and the hourly Directory check have no actor either. |
| 8.2 | HR1, PAY | Record the date, image digest, results and any issues privately. | HR and payroll have checked each result. Resolve failures before completing the [production checklist](OPERATIONS.md#before-using-employee-data). |
