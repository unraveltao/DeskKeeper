# DeskKeeper contributor guide

- Keep the CLI local-first. Development and tests use unique synthetic fixtures and explicit database paths; never run a negative test against a real management file or modify production assets, system settings, app registrations, or PATH.
- move is plan-only. apply, recover and verify --finalize require a specific plan and real user approval; --authorize records a reference, not an authentication mechanism. Never fabricate authorization. Do not auto-finalize; preserve unknown-state files.
- Describe checksum evidence separately from application launch, ACL/ADS, hard links, registry, service and shortcut behavior. Do not claim cross-volume or physical power loss verification from single-volume or process-kill tests.
- Run python scripts/build_winsqlite3_import.py once before building in a clean Windows GNU Rust checkout. Run format, check, clippy, unit/integration tests and release build. Hosted CI deliberately excludes the two hardware-dependent C:/E: tests; use isolated folders on distinct actual volumes to verify cross-volume behavior. Never commit raw local reports, databases, private asset paths, credentials, generated binary or import libraries.
- Keep user-facing behavior and the project Skill consistent. Update README and reference commands as needed; do not introduce GUI, service, or network sync without a separate scope decision.
