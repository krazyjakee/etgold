## Summary

<!-- Briefly describe what this PR changes and why. -->

## Related Issues

<!-- Link related issues or discussions, e.g. Closes #123 -->

## Testing & Verification

<!-- Describe how you verified the change (e.g., manual playtest, unit tests, `./scripts/validate.sh`). Include screenshots or clips for visual/UI changes. -->

## Checklist

- [ ] PR title follows [Conventional Commits](https://www.conventionalcommits.org/) (e.g. `feat(render): ...`, `fix(net): ...`)
- [ ] Domain crates remain Bevy-free (only `etgold-client*` crates depend on `bevy`)
- [ ] No copyrighted game assets (`.pk3`, `.bsp`, `.md3`, `.dm_84`, `etkey`, personal configs) are included
- [ ] Any new tests use an isolated temporary `fs_homepath` (never touching `$HOME/.etgold`)
- [ ] Every `unsafe` block (if any) includes a `// SAFETY:` comment
- [ ] Relevant documentation (`docs/`, `CHANGELOG.md`, etc.) is updated if needed
