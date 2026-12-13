# Norddal | Layout

Use id Tech 3 coordinates. East is +X, north is +Y and height is +Z.
32 units represent one metre. Spawn origins include player clearance.

## Ground and horizon

The terrain spans −32,768 to 32,768 on each axis. Sixteen 16,384 u tiles
share edge samples on a 64 u grid. Each has 257 × 257 samples with Z
encoded between −512 and 5,120. The play bounds are X −14,336…26,624
and Y −15,360…13,312. The outer slopes form the skyline.

## Anchors

| Location | X | Y | Ground Z | Access |
|---|---:|---:|---:|---|
| Allied barracks | −9728 | 1536 | 1664 | West fort and snow road |
| West fort | −5120 | 1024 | 1792 | Tunnel mouth and quarry descent |
| West fort spawn | −5120 | 736 | 1792 | South apron, opens when Allies send orders |
| West landing | −2880 | 0 | 1792 | South stairs |
| Bridge office | 0 | 0 | 1408 | Inspection walk from either landing |
| Frozen river | 0 | 0 | 0 | Ice under the middle span |
| Telegraph hut | 2048 | 6656 | 512 | Northern ice crossing |
| East landing | 2880 | 0 | 1792 | South stairs |
| Ice passage north | 3072 | −1472 | 640 | River fork and switchbacks to watch hut |
| Ice passage south | 3584 | −3584 | 512 | Tent camp and river |
| East bridgehead spawn | 3648 | −896 | 1664 | West of watch hut |
| Watch hut | 4096 | −896 | 1664 | East bridgehead |
| Snow shed | 6144 | 3584 | 1536 | Avalanche bypass |
| Avalanche lookout | 6656 | 7424 | 2432 | Ridge trail |
| Tent camp | 8448 | −10496 | 640 | Bonfire between two tents |
| Mountain siding | 10176 | −3456 | 1792 | Cliff ledge |
| Water tower | 10816 | −4608 | 1792 | South bend approach |
| Baggage yard | 20032 | −9920 | 1792 | Station approach |
| Ticket hall | 21632 | −9920 | 1792 | Raised floor at 1798 |
| Station cellar | 21632 | −10048 | 1576 | South exit |
| Axis woodshed | 24832 | −10496 | 1856 | Station and forest bypass |

## Railway

The nose starts at (20480, −9472, 1792) and runs west for 5120 u.
Two opposite 60° bends of radius 4608 u connect the cliff ledge to the
bridge straight at Y = 0. The nose finishes at X = −7680 when the rear
wall reaches the tunnel mouth at X = −5376. The gallery continues west
for the ending sequence. Total travel is about 32,638 u.

The four pivots trail the nose by 384, 1024, 1536 and 2048 u along the
route. Each model uses its own tangent. Coach floors sit 16 u above rail
datum, side lintels at 128 u and ceilings at 136 u. The rear openings
span local Y −56…−22 and 22…56 at Z 60…108 above rail datum.

The trestle spans 5760 u in five bays. Only the centre bay and office
fall. South stairs at both ends descend 384 u to the inspection walk.
The ice cave turns at Y = −2368 under the east bank. Its central chamber
climbs from Z 512 to 640 between X 3456 and 3200. Each mouth uses one
row of eight 64 u terrain cutouts. The north trail forks at Y = −1280.
The station cellar has a separate single row of cutouts.
