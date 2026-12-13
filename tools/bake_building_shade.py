"""Bake static, model-local contact and sky occlusion into the two settlement kits.

Run after exporting the buildings, from the repository root:
blender -b --factory-startup --python-exit-code 1 -P tools/bake_building_shade.py

Reads the exporters' flat, identity-transform GLBs directly. Retain their original
geometry, collision nodes, embedded images, VFS materials and UVs byte for byte.
Only etg_baked_ draw nodes use linear COLOR_0 for shading instead of wind weights.
"""

import json
import math
from pathlib import Path
import struct

from mathutils import Vector
from mathutils.bvhtree import BVHTree


def rays():
    # Uniform sphere in glTF Y-up coordinates, cosine-weighted per surface below.
    for i in range(48):
        y = (i + 0.5) / 24 - 1
        r = math.sqrt(1 - y * y)
        yield Vector((r * math.cos(i * 2.399963), y, r * math.sin(i * 2.399963)))


DIRECTIONS = tuple(rays())


def shade(tree, p, normal):
    origin = p + normal * 1.4
    total = close = shelter = 0.0
    for d in DIRECTIONS:
        weight = normal.dot(d)
        if weight <= 0:
            continue
        total += weight
        dist = tree.ray_cast(origin, d, 320.0)[3]
        # Ground also occludes the bottom of exposed walls, fading over the plinth.
        if d.y < -0.01 and origin.y >= 0:
            dist = min(dist if dist is not None else 320, -origin.y / d.y)
        if dist is not None:
            close += weight * max(0, 1 - dist / 36)
            shelter += weight * max(0, 1 - dist / 320) * max(0, d.y)
    # Keep enclosed rooms readable. Indirect skylight stays a little cooler than daylight.
    contact = close / max(total, 0.001)
    sky = min(1, 2.6 * shelter / max(total, 0.001))
    return bytes(round(255 * (1 - 0.42 * contact) * (1 - k * sky))
                 for k in (0.34, 0.30, 0.24)) + b'\xff'


def bake(path):
    raw = path.read_bytes()
    end = 20 + struct.unpack_from('<I', raw, 12)[0]
    doc = json.loads(raw[20:end])
    data = bytearray(raw[end + 8:])

    def read(index):
        acc = doc['accessors'][index]
        view = doc['bufferViews'][acc['bufferView']]
        start = view.get('byteOffset', 0) + acc.get('byteOffset', 0)
        fmt = struct.Struct({5123: '<H', 5125: '<I', 5126: '<3f'}[acc['componentType']])
        stride = view.get('byteStride', fmt.size)
        return [fmt.unpack_from(data, start + i * stride) for i in range(acc['count'])]

    vertices, triangles, surfaces = [], [], []
    for node in doc['nodes']:
        if node['name'].startswith('col_'):
            continue
        if any(k in node for k in ('matrix', 'translation', 'rotation', 'scale', 'children')):
            raise ValueError(f'{path}: expected baked transforms')
        if not node['name'].startswith('etg_baked_'):
            node['name'] = 'etg_baked_' + node['name']
        for prim in doc['meshes'][node['mesh']]['primitives']:
            attrs = prim['attributes']
            pos = [Vector(p) for p in read(attrs['POSITION'])]
            normals = [Vector(n) for n in read(attrs['NORMAL'])]
            indices = [i + len(vertices) for i, in read(prim['indices'])]
            triangles.extend(zip(*[iter(indices)] * 3))
            vertices.extend(pos)
            surfaces.append((attrs, pos, normals))

    tree = BVHTree.FromPolygons(vertices, triangles, all_triangles=True)
    for attrs, pos, normals in surfaces:
        colors = b''.join(shade(tree, p, n) for p, n in zip(pos, normals, strict=True))
        if 'COLOR_0' in attrs:
            acc = doc['accessors'][attrs['COLOR_0']]
            view = doc['bufferViews'][acc['bufferView']]
            if view.get('name') != 'settlement_shade' or view['byteLength'] != len(colors):
                raise ValueError(f'{path}: refusing to overwrite authored colors')
            start = view['byteOffset']
            data[start:start + len(colors)] = colors
        else:
            attrs['COLOR_0'] = len(doc['accessors'])
            doc['accessors'].append(dict(bufferView=len(doc['bufferViews']), count=len(pos),
                                         type='VEC4', componentType=5121, normalized=True))
            doc['bufferViews'].append(dict(name='settlement_shade', buffer=0, target=34962,
                                           byteOffset=len(data), byteLength=len(colors)))
            data.extend(colors)

    doc['buffers'][0]['byteLength'] = len(data)
    meta = json.dumps(doc, separators=(',', ':')).encode()
    meta += b' ' * (-len(meta) % 4)
    header = struct.pack('<4sIII4s', b'glTF', 2, len(meta) + len(data) + 28, len(meta), b'JSON')
    path.write_bytes(header + meta + struct.pack('<I4s', len(data), b'BIN\0') + data)
    print(f'Baked {path}')


for stem in ('house', 'farmhouse', 'cottage', 'jp_shop_house'):
    folder = (Path('maps/dublonisland/src/models/dublonisland/buildings') if stem == 'jp_shop_house'
              else Path('maps/ironvalley/props') / stem)
    for suffix in ('.glb', '_lod1.glb'):
        bake(folder / (stem + suffix))
