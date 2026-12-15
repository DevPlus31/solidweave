# Third-party test files

The `.usda` files in this folder are unmodified copies of files from
NVIDIA's usd-brep repository, `TestFiles/brep_validator/`:

- Repository: https://github.com/NVIDIA-Omniverse/usd-brep
- Commit: c9c5979f04cea8c38213004d4f04df0dcfb40d05
- Copyright (c) 2020-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
- License: Apache License 2.0, https://www.apache.org/licenses/LICENSE-2.0

`smlib_drilled_block.usda` and `smlib_cone_to_tip.usda` are not NVIDIA sample files:
they are our own shapes, exported with SMLib by
`tools/compare_with_nvidia/smlib_export.py`.

`smlib_drilled_block_0_4_0.usdc` and `smlib_drilled_block_0_8_0.usdc` are the same
shape, converted to the binary format by OpenUSD 26.11 (versions 0.4.0 and 0.8.0 of it).
