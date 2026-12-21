# Security policy

Teamstead handles employee records, leave, medical certificates and payslips.
Please report security problems privately so they can be fixed before they
are public.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: open the repository's
**Security** tab and choose **Report a vulnerability**.

Never report a vulnerability in a public issue, pull request or discussion.

## Supported versions

Teamstead has no 1.0 release yet. Until then, only the latest `main` is
supported, and fixes land there.

## What to include

- What the problem is and what an attacker could do with it.
- The affected component, for example OAuth, the MCP connector, the HR admin
  UI, payslip or document storage, or the deploy kit.
- The commit you tested.
- Steps to reproduce, with configuration (`APP_PROFILE` and relevant
  settings), requests and responses. Use synthetic data only, such as the
  local demo in [README.md](README.md).
- Any fix or mitigation you suggest.

Do not include real personal data or real secrets in a report.
