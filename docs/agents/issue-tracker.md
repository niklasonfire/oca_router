# Issue tracker: GitHub

Issues and specs for this repo live as GitHub issues on `niklasonfire/oca_router`. Use the `gh` CLI with `--repo niklasonfire/oca_router` from forks.

- **Create**: `gh issue create --title "..." --body-file <file>`
- **Read**: `gh issue view <number> --comments`
- **List**: `gh issue list --state open --json number,title,labels`
- **Label**: `gh issue edit <number> --add-label "..."`
- **Close**: `gh issue close <number> --comment "..."`

Use the [triage label mapping](triage-labels.md).

Work that belongs in the OCA stack (see ADR-0002) is filed on `niklasonfire/oca_rust_opus` and
linked from here, never implemented in this repo.

PRs as a request surface: no.

Use pull requests to submit changes and hardware acceptance reports.
