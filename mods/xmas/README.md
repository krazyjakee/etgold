# Christmas pack (`zz_etgold_xmas`)

A server-side Christmas theme. Install it on your server for the season and remove it
afterwards; clients download it like any other pk3.

## What players see

| | ET:Legacy / 2.60b clients | etgold |
|---|---|---|
| Presents for health packs, stockings for ammo packs | yes | yes |
| Snow globes (grenades), gold present (dynamite), blue present (landmine), sack (satchel), candy canes (smoke) | yes | yes |
| Airstrike planes become a reindeer sleigh dropping presents | yes | yes |
| Santa hats instead of helmets and caps (rank badges hidden) | yes | yes |
| Glitter and confetti bursts on pickups, explosions and gibs; tinsel instead of blood | no | yes (`scripts/xmas.etgfx`) |
| Light snow on maps without weather of their own | no | yes |

The models replace the stock ones wherever the game uses them, so held health packs, ammo
packs, landmines and smoke canisters are festive in third person too. First-person weapon
models are untouched.

etgold players can turn the effects off with `cg_modEffects 0`. The models are part of the
pk3, like any server content.

## Build and install

```sh
cargo run -p etgold-modkit -- build mods/xmas --out dist/
```

Copy `dist/zz_etgold_xmas_v<N>.pk3` into the server's mod directory (`legacy/` on ET:Legacy)
and restart the map. Make sure clients can download it (`sv_allowDownload 1`, or
`sv_wwwBaseURL`). Remove it after the season and restart the map.

Bump `version` in `pack.toml` whenever the content changes: clients cache pk3s by name.

## Sources

`src/models/*.glb` are the authoring sources (see `CREDITS.md`). `pack.toml` records where each
one goes and how it is sized; the numbers reproduce the old built-in client mode, measured from
the stock models.
