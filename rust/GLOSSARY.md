# Glossary

Each domain term of the original, what it means, and its name in the Rust app, so every unit names
the same thing the same way. Add terms as units bring them.

| Term in the original | Meaning | Rust name |
|---|---|---|
| Employee (`employees`) | A person in the company, keyed by an id such as `emp-alice`. Status `ACTIVE`, `SUSPENDED` or `TERMINATED`. | `Employee`, `EmployeeStatus` |
| Actor (`models.Actor`) | The employee a request acts for, loaded first in every domain call. | `Actor` |
| Reporting manager (`reporting_manager_id`) | The employee who decides someone's leave; never the employee themself. | `Employee::reporting_manager_id` |
| HR admin (`is_hr_admin`) | Uses the HR admin pages, and decides requests from employees who have no manager. | `Actor::is_hr_admin` |
| Leave type (`leave_types`) | A kind of leave, keyed by `code`; `requires_document` marks the types that need a supporting document. | `LeaveType` |
| Days (`NUMERIC(5,1)`) | A number of leave days, in tenths. The original always prints one decimal place (`"0.0"`). | `Days` (rust_decimal at scale 1) |
| Leave balance (`leave_balances`) | `entitled_days`, `used_days` and `held_days` (days held by pending requests) per employee, leave type and year. | `LeaveBalance` |
| Holiday (`holidays`) | A public holiday, left out when counting working days. | `Holiday` |
| Preview (`leave_previews`, `preview_id`) | The quote shown before submitting; `preview_id` is the submit's idempotency key. | `LeavePreview`, `PreviewId` |
| Leave request (`leave_requests`) | One request. Status `PENDING_DOCUMENT`, `PENDING_APPROVAL`, `APPROVED`, `REJECTED` or `CANCELLED`. | `LeaveRequest`, `RequestStatus` |
| Document status | `MISSING` or `RECEIVED`, on requests whose leave type requires a document. | `DocumentStatus` |
| Leave document (`leave_documents`) | A supporting file for a request, such as an MC: at most 10 MiB, kept in private storage. | `LeaveDocument` |
| MC | Medical certificate, the usual document for sick leave. | (term only) |
| Payslip (`payslips`) | A PDF per employee and pay period (`period_id`), uploaded by HR. | `Payslip`, `PayslipDownload` |
| Private storage (`LocalPrivateStorage`) | Files on disk under a private root, addressed by a validated object key. | `PrivateStorage`, `ObjectKey` |
| Audit log (`audit_log`) | Append-only record of actions: `hr_app` may only SELECT and INSERT. Written on a second connection, so it survives a rollback. | `AuditEntry` |
| Allowlist model (`AllowlistModel`) | A tool result type naming the only fields a chat may see. | one response struct per model, fields in the same order |
| Tool | One of the 10 MCP tools for the model: 6 read, 4 write. An 11th, `load_card`, serves only cards. | `tools` |
| Card | A tool's answer drawn in the chat, with buttons. | `mcp::cards` |
| Layer 2 auth (`Layer2AuthMiddleware`) | The bearer-token check in front of the MCP endpoint. | `McpAuthGate` |
| Registration type | How an OAuth client is known: `DCR`, `CIMD` (the client id is the URL of its metadata document; it signs in with `private_key_jwt`) or `STATIC`. | `RegistrationType` |
| Flow type | `MCP_OAUTH` (an MCP client's login) or `BROWSER_SSO` (a browser login for the payslip, document and admin pages). | `FlowType` |
| Login state, authorization code, refresh token, browser session | The OAuth and session rows. Codes require PKCE S256; refresh tokens rotate, with reuse detection. | `LoginState`, `AuthorizationCode`, `RefreshToken`, `BrowserSession` |
| Access token | An HS256 JWT, verified with a 5 s leeway. | `AccessToken` |
| Notifier (`TemplateEmailNotifier`) | Sends the submission, decision and cancellation emails, only after the commit. | `Notifier` |
| Reconcile (`DirectoryReconcileService`) | The job that syncs employees from Google Directory; `ReconcileSafetyError` stops it when a run would change too much. | `reconcile`, `ReconcileSafetyError` |
| Domain errors | `DomainError` with `ForbiddenError` and `ValidationError`; also `OAuthError`, `TokenValidationError` and `BulkUploadError`. | `DomainError::{Forbidden, Validation}`, `OAuthError`, `TokenValidationError`, `BulkUploadError` |
