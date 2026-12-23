# REVIEW.md

## Important

- A behaviour break, lost or rewritten session history, or a leaked secret.
- A tool, command or file access that runs without the permission check it had before.
- A change to a path in `.github/CODEOWNERS` whose pull request does not show how it was verified.

## Do not report

- What `scripts/verify.sh` checks: `format`, `suppressions`, `boundaries`, `lint`, `unit`.
- Recorded output under `docs/quality/evidence/` and `docs/quality/screenshots/`.

## Always check

- Each rule under "Discipline" in `AGENTS.md`, by name.
- Deleted tests, weakened assertions, and changes that stop a test from running.
- A path that moved or went away is updated in `docs/feature-map.md` and `.github/CODEOWNERS`.
- Each finding cites `file:line`.
