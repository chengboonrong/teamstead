# Connect to Teamstead

**Use only your managed work account and the approved [connector name].** Ask [IT help desk] for access. Share the time, client and reference privately. Never send passwords, codes, PDFs, diagnoses or medical certificates in chat.

## Employees and managers

- **[Claude Team or Enterprise](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)** — In Connectors, find the connector added by the organization owner. Select Connect, sign in with corporate Google and enable it in your conversation.
- **[ChatGPT Business or Enterprise](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)** — On the web, open Settings → Apps and find the published HR app. Choose Connect, complete work sign-in and select the app in chat. If missing, contact your workspace owner.

Ask “Show my leave balance for this year.” For leave, ask for a preview first. Check the dates, working days and balance before confirming. A preview lasts ten minutes. Split requests at New Year. For pending documents open the upload link in your browser. Only HR can open the file you upload. Your manager sees only whether it was received. Open payslip links there too. Check your own leave history before retrying. You can cancel pending requests. Contact [HR Operations] for approved leave corrections or a lost upload link.

Managers can ask “List pending leave for my direct reports.” Check the name, dates and document state. Only approve requests awaiting approval. Give a brief work-related reason for rejection. Report wrong or missing payslips privately to [Payroll]. For possible disclosure contact [Security hotline] immediately.

## HR quick guide

1. Sign in at `https://<host>/admin`. Confirm employee IDs, status, reporting lines, approved chat labels, document rules, both calendar years and opening balances. Under Employees, Manage keeps the profile, HR access, status and a verified email change as separate actions. All but the profile open a preview, and nothing changes until you confirm. A blank Manager ID sends that employee's requests to the HR queue.
2. Under Balances select Review CSV, then confirm by choosing the same file again within ten minutes. Use opening imports only before leave starts. You cannot set your own balance: leave your rows out and ask another HR admin to import them. Under Payslips enter the period, pay date and payroll's roster ID, then select Review ZIP. Publish only when every row is Verified. Stop on a mismatch and ask payroll for the right roster.
3. Review Leave Requests and Audit daily. Waiting requests come first. Open file shows an uploaded document, and each opening is audited. You can decide requests without a manager that are not your own, record a document received on paper, switch a one-day approval between a full and a half day with a reason, and cancel approved leave. Each action opens a preview, and nothing changes until you confirm. Terminating a manager alerts HR: reassign their reports under Employees. Verify revoked access immediately. Rehearse all of this once with the [acceptance walkthrough](WALKTHROUGH.md).

**Workspace owners.** Configure OAuth for `https://<host>/mcp/employee` in Claude Organization settings → Connectors and ChatGPT Workspace settings → Apps → Create. Scan and test with synthetic users before publishing to approved staff. Refresh both tool inventories after schema changes. Verify eleven tools, four of them writes. Keep `load_card` allowed: the cards in the chat use it.
