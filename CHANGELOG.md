# Changelog

## Unreleased

### Changed

- **Python `fsfast.S3FileSystem.default_block_size` is now 32 MiB.** It was
  50 MiB, s3fs's value. This is autotuner phase A0c, under owner
  decision 12 (docs/PLAN.md §13); details are in
  [docs/autotune/a0c.md](docs/autotune/a0c.md).
  - **What changes.** Calls that give no block size:
    - `open(path, "wb")` uploads multipart parts of 32 MiB instead of
      50 MiB;
    - `blockcache`/`background` reads use 32 MiB blocks.
  - **What does not change:**
    - ranged GETs stay 8 MiB (`cat_file`, `cat_ranges`, and default
      `readahead` reads), and their requests are byte-for-byte the same;
    - `put`/`put_file`/`pipe_file` parts: the backend's 16 MiB
      `part_size`, as before;
    - GCS (16 MiB), Azure and the Rust/CLI defaults;
    - any value you set yourself.
  - **Measured effect.** RustFS emulator, toxiproxy at 20 ms / 1 Gbit/s
    and 80 ms / 100 Mbit/s, 256 and 512 MiB objects:
    - uploads are no slower in any cell (lowest one-sided 90% bound of
      new ÷ old 0.985), and about 2% faster at 20 ms on 256 MiB;
    - reads are unchanged (bounds 0.976-0.999, identical requests);
    - sparse `blockcache` reads fetch up to 28% fewer bytes;
    - uploads send more PUT requests: 10 instead of 8 for 256 MiB (+25%),
      18 instead of 13 for 512 MiB;
    - buffered part memory per upload is up to 320 MiB instead of 500 MiB
      with 10 parts in flight.
  - **Explicit values win and are reported as the user's.** A
    `default_block_size` given to the constructor is now reported as the
    user's (`instance`) on `open()` even when it equals the class default.
  - **To restore the old behaviour exactly**, either:
    - set `fsfast.S3FileSystem.default_block_size = 50 * 2**20` before
      creating filesystems; or
    - pass `open(path, "wb", block_size=50 * 2**20)` per file.
  - **The constructor option is not an exact restore.**
    `S3FileSystem(default_block_size=50 * 2**20)` (also through
    `storage_options={"default_block_size": 52428800}`) restores the
    `open()` sizes, but it also reaches the backend: `put`/`put_file`/
    `pipe_file` then upload 50 MiB parts instead of 16 MiB, and the
    backend's `part_size` is reported user-pinned. That was already so
    before A0c.
  - **`default_block_size=0`** means "not given", as in s3fs. It is no
    longer forwarded to the backend, which reported it as a user pin.
  - **s3fs parity.** s3fs's `test_change_defaults_only_subsequent`, which
    asserts the literal 50 MiB, is an expected failure in the compliance
    run.
