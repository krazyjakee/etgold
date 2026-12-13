# Norddal | Winter night

Use these sRGB art targets across terrain, scenery and props. The sky and light
rows describe the final view. Sample the other rows as diffuse colours before
night lighting. Preserve value differences in the shadows.

| Surface | Dark → light | Placement |
|---|---|---|
| Clear sky | `#08152F` → `#526C92` | Zenith to horizon behind the black trestle |
| Blizzard sky | `#263751` → `#889FB7` | Lower cloud hides the moon, no star field |
| Frozen river | `#304560` → `#819CB5` | Blue-grey plates with snow-filled edges, no ocean |
| R · drift | `#C0CEDC` → `#E2E9ED` | Unbroken banks and roofs |
| G · packed snow | `#91A1AF` → `#B7C4CC` | Cold paths, compressed platform margins |
| B · granite | `#414655` → `#727983` | Cliff cuts, moraine and boulders |
| A · ballast | `#383941` → `#695F59` | Rail bed and churned yard entrances |
| Ice vault | `#244564` → `#91C5D9` | Folded blue seams, pale lip, dark interior bends |
| GPU grass | `#786F60` → `#ACA18C` | Sparse dry sedge poking through sheltered edges only |
| Spruce canopy | `#172B33` → `#3B5353` | Tiered boughs with separate snow caps |
| Spruce / birch trunks | `#423931` → `#685947` / `#929496` → `#C6C8C7` | Group birch by the water |
| Scots pine | `#192E2E` → `#3E554A` | Open crowns above the spruce |
| Juniper | `#1D3538` → `#46605A` | Low, snow-dusted branches |
| Willow / heather | `#47382D` → `#7D634D` / `#363A2E` → `#6A5C46` | Bare twigs and ground cover |
| Steel / concrete | `#222934` → `#49515A` / `#646974` → `#929398` | Riveted steel towers, pale feet and west fort |
| Depot / canvas | `#51382C` → `#906D4B` / `#494A37` → `#837554` | Sawn logs, olive tents |
| Coach / locomotive | `#203732` → `#405348` / `#191D24` → `#383940` | Bottle-green boards, soot-black boiler |
| Window / petroleum lamp | `#D48B40` → `#FFD591` | Small, isolated islands of light |
| Bonfire | `#E26624` → `#FFE9A3` | Broad amber snow bounce, bright core, dark outer paths |

Moonlight comes from the northwest. Proposed light direction in Z-up is
`[0.5, -0.5, -0.7071]`, with shadows falling southeast. Keep the bridge dark
against the far snowfield. Hide distant forest detail with vista haze. During
the storm, layer separate playable fog and moving snow over the same terrain.
Keep doors, steps and nearby silhouettes visible, even on low effects settings.

A cold blue path should always be visible outside the bonfire's light. Aim for
warm spill across the whole tent clearing, up the trunks and onto the canvas.
Occlude it behind log piles. Lanterns should still mark the tent entrances before
the bonfire lights. Give the coach windows enough contrast to read its motion
from the ice without revealing every cabin from across the map.
