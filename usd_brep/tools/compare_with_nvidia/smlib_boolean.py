"""Run the same boolean operations in NVIDIA's SMLib and in mini_brep, and
compare volume, area, topology counts and shells.

    cargo run -q -p mini_brep --example boolean_cases > cases.json
    python smlib_boolean.py <usd-brep checkout> cases.json

Needs a built checkout and Python 3.12 (see smlib_import.py). Exits 1 if any
volume differs by more than 1e-5 relative (SMLib integrates curved solids
numerically, to a few parts in a million), any area by more than 1e-3, or any
count of a solid with only flat faces. Counts of curved results may differ
without either being wrong, and are only reported: SMLib keeps the seam of a
cylinder or sphere where an uncut face crosses it, mini_brep merges across it
and splits curved faces that are not (u, v) rectangles.
"""
import json
import os
import sys


def main():
    root = os.path.abspath(sys.argv[1])
    release = os.path.join(root, "_build", "windows-x86_64", "release")
    os.environ.setdefault("OMNISOLID_PLUGIN_PATH", os.path.join(root, "_build", "schema", "omniSolid", "resources"))
    sys.path.insert(0, release)
    for d in (release, os.path.join(release, "extraLibs")):
        if os.path.isdir(d):
            os.add_dll_directory(d)
    import usd_brep as sm

    ops = {"Union": sm.boolean_union, "Difference": sm.boolean_difference, "Intersection": sm.boolean_intersection}
    builders = {
        "box": sm.create_box,
        "cylinder": sm.create_cylinder,
        "sphere": sm.create_sphere,
        "torus": sm.create_torus,
        "cone": sm.create_cone,
    }

    def build(s):
        solid = builders[s["kind"]](tuple(s["p"][:3]), *s["p"][3:])
        for axis, degrees in zip([(1, 0, 0), (0, 1, 0)], s["turn"]):
            if degrees:
                sm.rotate(solid, (0, 0, 0), axis, degrees)
        return solid

    ok_all = True
    for case in json.load(open(sys.argv[2])):
        r = ops[case["op"]](build(case["a"]), build(case["b"]))
        v = r.volume(relative_accuracy=1e-10)
        counts = (r.vertex_count(), r.edge_count(), r.face_count())
        ours = (case["V"], case["E"], case["F"])
        dv = abs(v - case["volume"]) / max(abs(v), 1e-12)
        da = abs(r.area(relative_accuracy=1e-8) / case["area"] - 1)
        flat = case["a"]["kind"] == case["b"]["kind"] == "box"
        ok = dv < 1e-5 and da < 1e-3 and (counts == ours or not flat) and r.is_manifold_solid()
        ok_all &= ok
        print(
            f"{'PASS' if ok else 'FAIL'}  {case['name']:<22} volume ours {case['volume']:.9f} SMLib {v:.9f} "
            f"(rel {dv:.1e})  V/E/F ours {ours} SMLib {counts}"
            f"{'' if counts == ours else '  divided differently'}"
        )
    sys.exit(0 if ok_all else 1)


if __name__ == "__main__":
    main()
