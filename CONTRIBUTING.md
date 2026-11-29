# Contributing to ETGold

## Architecture Rules

1. **Keep domain crates Bevy-free:** Only `etgold-client` may depend on `bevy`. All other workspace crates must remain Bevy-free.
2. **Never commit proprietary game assets:** `.pk3`, `.bsp`, `.md3`, `.mdm`, `.mdx`, `.dm_84`, `etkey`, and personal `etconfig.cfg` files are excluded via `.gitignore`.
3. **Preserve isolated testing:** Any automated tests or scripts must use a temporary isolated `fs_homepath` and never mutate `$HOME/.etgold`.

## Development Workflow

```bash
# Run client locally (auto-detects ~/etlegacy if present)
./scripts/run_dev.sh
```

Formatting, lints, and the full test suite are run by CI (`.github/workflows/ci.yml`). Run the full suite locally (`scripts/validate.sh`) only before a release or when explicitly needed.
