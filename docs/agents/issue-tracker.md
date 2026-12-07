# Issue tracker: GitHub

Issues and specs for this repo live as GitHub issues on `niklasonfire/oca_router`. Use the `gh` CLI.

- **Create**: `gh issue create --title "..." --body-file <file>`
- **Read**: `gh issue view <number> --comments`
- **List**: `gh issue list --state open --json number,title,labels`
- **Label**: `gh issue edit <number> --add-label "..."`
- **Close**: `gh issue close <number> --comment "..."`

Triage label: `ready-for-agent` means the issue is specified well enough for an agent to pick up.

Work that belongs in the OCA stack (see ADR-0002) is filed on `niklasonfire/oca_rust_opus` and
linked from here, never implemented in this repo.

PRs as a request surface: no.
