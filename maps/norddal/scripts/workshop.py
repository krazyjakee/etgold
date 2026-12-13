"""Convex railway details. All dimensions are in map coordinates, including signs."""
from math import cos, sin, tau

import numpy as np
from scipy.spatial import ConvexHull


def convex_brush(points, material, *, snow=False):
    """Emit each hull plane once, winding its three points clockwise from outside."""
    vertices = np.rint(points).astype(int)
    hull = ConvexHull(vertices)
    seen = set()
    lines = []
    for (a, b, c), plane in zip(hull.simplices, hull.equations):
        key = tuple(plane.round(7))
        if key in seen:
            continue
        seen.add(key)
        p, q, r = vertices[[a, b, c]]
        if np.cross(r - p, q - p) @ plane[:3] < 0:
            q, r = r, q
        face = " ".join(f"( {x} {y} {z} )" for x, y, z in (p, q, r))
        texture = "drift" if snow and plane[2] > 0.44 else material
        lines.append(f"{face} textures/norddal/{texture} 0 0 0 0.5 0.5")
    return "{\n" + "\n".join(lines) + "\n}"


def drum(axis, x, y, z, length, radius, material, sides=12, end_radius=None):
    """Capped polygonal cylinder or frustum, from the first cap in +axis."""
    def ring(offset, r):
        def point(i):
            a = tau*(i+0.5)/sides
            u, v = round(r*cos(a), 3), round(r*sin(a), 3)
            dx, dy, dz = {"x": (offset,u,v), "y": (v,offset,u), "z": (u,v,offset)}[axis]
            return f"( {x+dx:.3f} {y+dy:.3f} {z+dz:.3f} )"
        return [point(i) for i in range(sides)]

    a = ring(0, radius)
    b = ring(length, radius if end_radius is None else end_radius)
    faces = [a[:3], b[2::-1]] + [(a[i-1], b[i-1], a[i]) for i in range(sides)]
    return "{\n" + "".join(f"{p} {q} {r} textures/norddal/{material} 0 0 0 0.25 0.25\n"
                             for p,q,r in faces) + "}"


def plaque(brush, x, y, z, side, width, height, name):
    """One outward-facing 512 x 128 enamel plate with dark steel edges."""
    dx, dy = {"E": (1,0), "W": (-1,0), "N": (0,1), "S": (0,-1)}[side]
    hx = 2 if dx else width/2
    hy = 2 if dy else width/2
    lines = brush(x-hx, y-hy, z-height/2, x+hx, y+hy, z+height/2, "steel").splitlines()
    i = " WESN".index(side)
    plane = lines[i].split("textures/")[0]
    u = 256 - (dx*y-dy*x)*512/width
    v = 64 + z*128/height
    lines[i] = (f"{plane}textures/norddal/{name} [ {-dy} {dx} 0 {u:g} ] "
                f"[ 0 0 -1 {v:g} ] 0 {width/512} {height/128}")
    return "\n".join(lines)


def newspaper(brush, x, y, z, width=22):
    """Project one issue on the top face, readable from the south."""
    lines = brush(x,y,z,x+width,y+width,z+1,"linen").splitlines()
    plane = lines[6].split("textures/")[0]
    scale = width/256
    lines[6] = (f"{plane}textures/norddal/newspaper [ 1 0 0 {-x/scale:g} ] "
                f"[ 0 -1 0 {y/scale:g} ] 0 {scale} {scale}")
    return "\n".join(lines)
