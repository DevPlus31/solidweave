"""Build solids in NVIDIA's SMLib and export them, to test our importer on
files we did not write.

    python smlib_export.py <usd-brep checkout> OUT_DIR
    cargo run -q -p usd_brep --example import_files -- OUT_DIR

Writes one .usda per solid and expected.txt (file, volume, area), which the
example compares with what mini_brep computes after importing. The expected
values are exact, worked out by hand as a formula or as an integral done to
rounding, because SMLib's own integration stops
short: at its best setting a sphere's area is off by 2.9e-4 and a wedge's
volume by 2.3e-6. They are checked against SMLib to 1e-3 to catch a wrong
formula. Needs a built checkout and Python 3.12 (see smlib_import.py).
"""
import math
import os
import sys


def around(f, n=200):
    """The integral of f(t) from -pi/2 to pi/2, for an f that goes on smoothly
    and repeats every pi: evenly spaced points then give it to rounding."""
    return math.pi / n * math.fsum(f(math.pi * (k / n - 0.5)) for k in range(n))


def main():
    root, out = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    release = os.path.join(root, "_build", "windows-x86_64", "release")
    os.environ.setdefault("OMNISOLID_PLUGIN_PATH", os.path.join(root, "_build", "schema", "omniSolid", "resources"))
    sys.path.insert(0, release)
    for d in (release, os.path.join(release, "extraLibs")):
        if os.path.isdir(d):
            os.add_dll_directory(d)
    import usd_brep as sm

    box = sm.create_box((0, 0, 0), 10, 8, 4)
    solids = {
        "cylinder": sm.create_cylinder((1, 2, 3), 2, 5),
        "cone": sm.create_cone((0, 0, 0), 3, 1, 4),
        "cone_to_tip": sm.create_cone((0, 0, 0), 3, 0, 4),
        "sphere": sm.create_sphere((1, 0, 0), 2),
        "torus": sm.create_torus((0, 0, 1), 5, 1),
        "partial_cylinder": sm.create_partial_cylinder((0, 0, 0), 2, 5, 0, 120),
        "partial_cone": sm.create_partial_cone((0, 0, 0), 3, 1, 4, 30, 250),
        "partial_torus": sm.create_partial_torus((0, 0, 0), 5, 1, 0, 90),
        "bent_box": sm.create_cylindrical_box((0, 0, 0), 4, 2, 3, 0, 90),
        "drilled_block": sm.boolean_difference(box.copy(), sm.create_cylinder((5, 4, -1), 2, 6)),
        "blind_hole": sm.boolean_difference(box.copy(), sm.create_cylinder((5, 4, 2), 2, 6)),
        "boss": sm.boolean_union(box.copy(), sm.create_cylinder((5, 4, 4), 2, 3)),
        "notched_edge": sm.boolean_difference(box.copy(), sm.create_cylinder((5, 0, -1), 2, 6)),
        "spherical_pocket": sm.boolean_difference(box.copy(), sm.create_sphere((5, 4, 4), 2)),
        "cross_drilled": sm.boolean_difference(sm.create_cylinder((0, 0, 0), 3, 8), sm.create_sphere((3, 0, 4), 1)),
        "slanted_cut": sm.boolean_difference(
            sm.create_cylinder((0, 0, -5), 2, 10), sm.rotate(sm.create_box((-9, -9, 0), 18, 18, 9), (0, 0, 0), (1, 0, 0), 35)
        ),
        "cross_hole": sm.boolean_difference(
            sm.create_cylinder((0, 0, -5), 2, 10), sm.rotate(sm.create_cylinder((0, 0, -5), 1, 10), (0, 0, 0), (0, 1, 0), 90)
        ),
        "equal_pipes_middle": sm.boolean_intersection(
            sm.create_cylinder((0, 0, -5), 2, 10), sm.rotate(sm.create_cylinder((0, 0, -5), 2, 10), (0, 0, 0), (0, 1, 0), 90)
        ),
    }
    pi, slant = math.pi, math.sqrt(20)
    turn = 220 / 360

    # A rod of radius 3 without a ball of radius 1 centred on its wall: lost
    # volume (slice by slice, each where two discs overlap), lost wall, and
    # the ball's surface inside. The terms that would not repeat smoothly are
    # integrated by hand.
    sin, cos, sqrt, asin = math.sin, math.cos, math.sqrt, math.asin
    bite = 2 * pi / 3 + around(lambda t: cos(t) * ((18 - cos(t) ** 2) * asin(cos(t) / 6) - 3 * cos(t) * sqrt(1 - cos(t) ** 2 / 36)))
    bite_wall = around(lambda t: 2 * cos(t) ** 2 / sqrt(1 - sin(t) ** 2 / 36))
    bite_ball = 2 * pi - around(lambda t: 2 * cos(t) * asin(cos(t) / 6))
    # A rod of radius 2 without one of radius 1 square across it.
    hole = around(lambda t: 4 * cos(t) ** 2 * sqrt(4 - sin(t) ** 2))
    hole_mouths = around(lambda t: 4 * cos(t) ** 2 / sqrt(1 - sin(t) ** 2 / 4))
    hole_wall = around(lambda t: 4 * sqrt(4 - sin(t) ** 2))
    exact = {
        "cross_drilled": (72 * pi - bite, 66 * pi - bite_wall + bite_ball),
        "slanted_cut": (20 * pi, 24 * pi + 4 * pi / cos(math.radians(35))),
        "cross_hole": (40 * pi - hole, 48 * pi - hole_mouths + hole_wall),
        "equal_pipes_middle": (128 / 3, 64),
        "cylinder": (20 * pi, 28 * pi),
        "cone": (52 * pi / 3, 4 * pi * slant + 10 * pi),
        "cone_to_tip": (12 * pi, 24 * pi),
        "sphere": (32 * pi / 3, 16 * pi),
        "torus": (10 * pi**2, 20 * pi**2),
        "partial_cylinder": (20 * pi / 3, 28 * pi / 3 + 20),
        "partial_cone": (turn * 52 * pi / 3, turn * (4 * pi * slant + 10 * pi) + 16),
        "partial_torus": (2.5 * pi**2, 5 * pi**2 + 2 * pi),
        "bent_box": (5 * pi, 12.5 * pi + 8),
        "drilled_block": (320 - 16 * pi, 304 + 8 * pi),
        "blind_hole": (320 - 8 * pi, 304 + 8 * pi),
        "boss": (320 + 12 * pi, 304 + 12 * pi),
        "notched_edge": (320 - 8 * pi, 288 + 4 * pi),
        "spherical_pocket": (320 - 16 * pi / 3, 304 + 4 * pi),
    }
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "expected.txt"), "w") as f:
        for name, solid in solids.items():
            theirs = solid.volume(relative_accuracy=1e-8), solid.area(relative_accuracy=1e-8)
            volume, area = exact[name]
            for mine, smlib in zip((volume, area), theirs):
                assert abs(mine / smlib - 1) < 1e-3, f"{name}: {mine} but SMLib has {smlib}"
            sm.usd.export_brep(solid, os.path.join(out, name + ".usda"))
            f.write(f"{name}.usda {volume!r} {area!r}\n")
    print(f"wrote {len(solids)} solids to {out}")


if __name__ == "__main__":
    main()
