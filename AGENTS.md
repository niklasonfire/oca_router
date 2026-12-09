# OCA Router contributor instructions

Use the linked issue or contributor request as the scope. Submit changes in
a focused pull request from a branch or fork. Leave merging and issue
closure to maintainers.

Include third-party material in commits, PR descriptions, or attachments
only when redistribution is permitted. For AES standards and vendor manuals,
link to the publisher, cite the relevant section, and describe the behavior
in your own words. Identify the source and license of any third-party
material you include.

## Agent skills

### Issue tracker

Track requests and specs in GitHub Issues on `niklasonfire/oca_router`.
See [Issue tracker](docs/agents/issue-tracker.md).

### Triage labels

Use the default Matt Pocock triage labels. See the
[triage label mapping](docs/agents/triage-labels.md).

### Domain docs

Use the terms in [GLOSSARY.md](GLOSSARY.md) in code, tests, and docs.
Before changing behavior, read the relevant ADRs and surface any conflict.
See [Domain docs](docs/agents/domain.md) for the single-context layout.

## Verification

Run the checks relevant to your change from the
[CI workflow](.github/workflows/ci.yml). In the pull request, record which
checks ran, their results, and any checks you could not run.

## Hardware acceptance

For physical-device tests, follow the
[hardware acceptance runbook](docs/acceptance/adapter-hardware.md).
Submit the YAML report with the actual physical model, Device Profile,
firmware, Gateway commit, and observed results. Record simulator results
as simulator evidence. Use the report outcome when updating the README
compatibility matrix.
