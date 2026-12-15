"""Exchange binary .usdc files with OpenUSD, in both directions.

    python usdc_exchange.py USDC_FILES_EXE FILE.usda...

USDC_FILES_EXE is the built example `usdc_files`. Needs `pip install usd-core`.

1. OpenUSD writes each file as .usdc, in every version of the format it can
   write; we read it and compare with the text file.
   Files that declare types OpenUSD does not have (some of NVIDIA's broken test
   files do) are left out: OpenUSD cannot write their values.
2. We write each file as .usdc; OpenUSD opens it and every prim's type, API
   schemas, attributes and relationships are compared with the text file's.
"""
import os, subprocess, sys, tempfile

VERSIONS = ["0.4.0", "0.5.0", "0.6.0", "0.7.0", "0.8.0", "0.9.0", "0.10.0", "0.12.0"]


def export(out, files):
    from pxr import Sdf

    for i, f in enumerate(files):
        Sdf.Layer.FindOrOpen(f).Export(os.path.join(out, f"{i}.usdc"))


def has_unknown_types(path):
    from pxr import Sdf

    layer, found = Sdf.Layer.FindOrOpen(path), []

    def visit(p):
        spec = layer.GetObjectAtPath(p)
        if isinstance(spec, Sdf.AttributeSpec) and spec.typeName.type.isUnknown:
            found.append(p)

    layer.Traverse("/", visit)
    return bool(found)


def describe(layer):
    """What our reader keeps of a layer, as {path: ...}."""
    found = {}

    def visit(path):
        spec = layer.GetObjectAtPath(path)
        if path.IsPrimPath():
            apis = spec.GetInfo("apiSchemas")
            names = list(apis.prependedItems) + list(apis.explicitItems) + list(apis.appendedItems)
            children = [c.name for c in spec.nameChildren]
            found[path] = (str(spec.specifier), spec.typeName, sorted(names), children)
        elif path.IsPrimPropertyPath():
            if hasattr(spec, "targetPathList"):
                ops = spec.targetPathList
                found[path] = sorted(str(p) for p in ops.GetAddedOrExplicitItems())
            elif not spec.connectionPathList.GetAddedOrExplicitItems():  # connections are not kept
                found[path] = (str(spec.typeName), str(spec.variability), repr(spec.default))

    layer.Traverse("/", visit)
    for name in ("defaultPrim", "metersPerUnit", "upAxis"):
        found[name] = layer.pseudoRoot.GetInfo(name)
    return found


def main():
    exe, files = sys.argv[1], sys.argv[2:]
    if exe == "--export":
        return export(files[0], files[1:])
    from pxr import Sdf

    exe = os.path.abspath(exe)
    failed = False
    unknown = [f for f in files if has_unknown_types(f)]
    files = [f for f in files if f not in unknown]
    print(len(files), "files;", len(unknown), "left out for their unknown types")
    with tempfile.TemporaryDirectory() as tmp:
        for version in VERSIONS:
            out = os.path.join(tmp, version)
            os.mkdir(out)
            env = dict(os.environ, USD_WRITE_NEW_USDC_FILES_AS_VERSION=version)
            subprocess.run([sys.executable, __file__, "--export", out, *files], env=env, check=True, capture_output=True)
            pairs = [p for i, f in enumerate(files) for p in (f, os.path.join(out, f"{i}.usdc"))]
            with open(pairs[1], "rb") as f:
                version = ".".join(map(str, f.read(11)[8:]))
            r = subprocess.run([exe, "compare", *pairs], capture_output=True, text=True, encoding="utf-8")
            print(f"OpenUSD writes {version}, we read:", r.stdout.strip() or r.stderr)
            failed |= r.returncode != 0 or " 0 not" not in r.stdout

        ours = os.path.join(tmp, "ours")
        os.mkdir(ours)
        written = [os.path.join(ours, f"{i}.usdc") for i in range(len(files))]
        r = subprocess.run([exe, "write", *(x for p in zip(files, written) for x in p)], capture_output=True, text=True, encoding="utf-8")
        print("we write:", r.stdout.strip() or r.stderr)
        same, different = 0, []
        for f, path in zip(files, written):
            if os.path.exists(path):
                a, b = describe(Sdf.Layer.FindOrOpen(f)), describe(Sdf.Layer.FindOrOpen(path))
                if a == b:
                    same += 1
                else:
                    keys = [str(k) for k in a.keys() | b.keys() if a.get(k) != b.get(k)]
                    different.append(f"{f}: {sorted(keys)[:5]}")
        print("OpenUSD reads ours:", same, "the same,", len(different), "different")
        print(*different, sep="\n")
        failed |= bool(different) or same == 0
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
