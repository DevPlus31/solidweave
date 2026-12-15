"""Run NVIDIA's validator on the files of `tests/broken_files.rs`.

    BROKEN_FILES_DIR=DIR cargo test -p usd_brep --test broken_files
    OMNISOLID_PLUGIN_PATH=... python broken_files.py REPO DIR

A file named BA_xxx.usda must be refused with that code, any other accepted.
"""
import glob, os, sys


def main():
    repo, folder = sys.argv[1:3]
    sys.path.insert(0, os.path.join(repo, "tools"))
    os.environ.setdefault("OMNISOLID_PLUGIN_PATH", os.path.join(repo, "source/schema/omniSolid/resources"))
    from brep_validator import validate

    wrong = 0
    files = sorted(glob.glob(os.path.join(folder, "*.usda")))
    for path in files:
        name = os.path.basename(path)[: -len(".usda")]
        codes = sorted(validate.validate_file(path, brep_only=True, workers=1).issue_summary)
        agrees = name.replace("_", ".") in codes if name.startswith("BA_") else not codes
        wrong += not agrees
        print("ok      " if agrees else "DIFFERS ", name, codes)
    print(f"{len(files) - wrong}/{len(files)} as expected")
    return 1 if wrong or not files else 0


if __name__ == "__main__":
    sys.exit(main())
