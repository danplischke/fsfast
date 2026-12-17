# GPU reads (GPUDirect Storage, DLPack, CUDA Array Interface, nvCOMP): specifications

Retrieved 2026-12-17. Used by: GitHub issue #12 (read from any backend into GPU memory with batched
ranges and GPU decompression; results expose `__cuda_array_interface__` and DLPack). No fsfast crate
exists for this yet; it would sit on top of `fsfast-engine`'s parallel ranged reads and
`fsfast-core::coalesce_ranges`, with the Python surface in `crates/fsfast-py` / `python/fsfast/`.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| dlpack.h | DLPack C ABI v1.4: `DLDevice`, `DLDataType`, `DLTensor`, `DLManagedTensor`, `DLManagedTensorVersioned` (flags, read-only, copied), version macros | https://github.com/dmlc/dlpack/blob/main/include/dlpack/dlpack.h | Apache-2.0 (dmlc/dlpack) |
| dlpack-python-spec.rst | Python protocol: `__dlpack__(stream=, max_version=, dl_device=, copy=)`, `__dlpack_device__`, PyCapsule names `dltensor`/`dltensor_versioned` and `used_` renaming, deleter rules | https://github.com/dmlc/dlpack/blob/main/docs/source/python_spec.rst | Apache-2.0 |
| dlpack-overview.rst | DLPack project overview, design goals, adopters | https://github.com/dmlc/dlpack/blob/main/docs/source/index.rst | Apache-2.0 |
| array-api-data-interchange.rst | Python array API standard, "Data interchange mechanisms" (DLPack as the interchange protocol, `from_dlpack`, stream semantics) | https://github.com/data-apis/array-api/blob/main/spec/draft/design_topics/data_interchange.rst | MIT (Consortium for Python Data API Standards) |
| cuda-array-interface.rst | CUDA Array Interface v3: `__cuda_array_interface__` dict (`shape`, `typestr`, `data`, `version`, `strides`, `descr`, `mask`, `stream`), stream synchronisation rules, lifetime | https://github.com/numba/numba/blob/main/docs/source/cuda/cuda_array_interface.rst | BSD-2-Clause (Anaconda, Inc. / Numba) |
| kvikio-README.md | KvikIO overview: cuFile bindings, POSIX fallback when GDS is unavailable, remote (HTTP/S3) reads into device memory | https://github.com/rapidsai/kvikio/blob/main/README.md | Apache-2.0 |
| kvikio-quickstart.rst | KvikIO Python quickstart (`CuFile`, `pread`/`pwrite` futures) | https://github.com/rapidsai/kvikio/blob/main/docs/source/quickstart.rst | Apache-2.0 |
| kvikio-remote-file.rst | KvikIO `RemoteFile` (HTTP/S3 into host or device buffers) | https://github.com/rapidsai/kvikio/blob/main/docs/source/remote_file.rst | Apache-2.0 |
| kvikio-runtime-settings.rst | KvikIO tuning knobs: compat mode, thread pool, task size, bounce buffers, GDS threshold, HTTP retries | https://github.com/rapidsai/kvikio/blob/main/docs/source/runtime_settings.rst | Apache-2.0 |
| bigwig-loader-README.md | Context for issue #12: batched GPU decoding of BigWig (zlib-compressed blocks) via nvCOMP/CuPy | https://github.com/pfizer-opensource/bigwig-loader/blob/main/README.md | Apache-2.0 |

Apache-2.0 notice: the files above are unmodified copies; the license text is at
https://www.apache.org/licenses/LICENSE-2.0.

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/gpu/cufile-api-reference.pdf (+ .txt) | GDS cuFile API reference (71 pp): `cuFileDriverOpen`, `cuFileHandleRegister`, `cuFileBufRegister`, `cuFileRead`/`cuFileWrite`, `cuFileReadAsync` (stream API), batch API (`cuFileBatchIOSetUp`/`Submit`/`GetStatus`), error codes, `cufile.json` | https://docs.nvidia.com/gpudirect-storage/pdf/api-reference.pdf | NVIDIA proprietary |
| .cache/gpu/gds-overview-guide.pdf (+ .txt) | GPUDirect Storage overview: architecture, supported filesystems, compat mode, alignment requirements | https://docs.nvidia.com/gpudirect-storage/pdf/overview-guide.pdf | NVIDIA proprietary |
| .cache/gpu/gds-design-guide.pdf (+ .txt) | GDS design guide: data path, bounce buffers, when GDS helps | https://docs.nvidia.com/gpudirect-storage/pdf/design-guide.pdf | NVIDIA proprietary |
| .cache/gpu/nvcomp-index.md | nvCOMP landing page | https://docs.nvidia.com/cuda/nvcomp/index.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-getting_started.md | nvCOMP getting started, thread safety, logging | https://docs.nvidia.com/cuda/nvcomp/getting_started.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-api_comparison.md | High-level C++ vs low-level batched C API vs Python | https://docs.nvidia.com/cuda/nvcomp/api_comparison.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-algorithm_selection.md | Codec comparison (LZ4, Snappy, Zstd, Deflate/GDeflate, Bitcomp, Cascaded, ANS) | https://docs.nvidia.com/cuda/nvcomp/algorithm_selection.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-c_api.md | Low-level batched C API (`nvcompBatched*DecompressAsync`, temp-size queries, per-chunk statuses) — 260 KB | https://docs.nvidia.com/cuda/nvcomp/c_api.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-gdeflate.md | GDeflate format | https://docs.nvidia.com/cuda/nvcomp/gdeflate.html | NVIDIA proprietary |
| .cache/gpu/nvcomp-decompression_engine_faq.md | Hardware decompression engine (Blackwell) FAQ | https://docs.nvidia.com/cuda/nvcomp/decompression_engine_faq.html | NVIDIA proprietary |

The github.com/NVIDIA/nvcomp repository is archived and contains only a README plus the NVIDIA SDK
license agreement (not a permissive license), so nothing from it is committed. Docs moved to
docs.nvidia.com and samples to github.com/NVIDIA/CUDALibrarySamples/tree/main/nvCOMP.

## Notes for implementers
- Exporting results: implement DLPack first (`__dlpack__` returning a `dltensor_versioned` capsule
  when the consumer passes `max_version >= (1, 0)`, else the legacy `dltensor`), plus
  `__dlpack_device__` returning `(kDLCUDA, device_id)`. Honour the `stream` argument: the producer
  must make the consumer's stream wait on the copy/decompress stream before returning
  (dlpack-python-spec.rst, array-api-data-interchange.rst). `__cuda_array_interface__` v3 has the
  same obligation through its `stream` key (cuda-array-interface.rst, "Synchronization").
- Bytes in device memory are 1-D `uint8` (`DLDataType{kDLUInt, 8, 1}`, typestr `"|u1"`); set the
  DLPack read-only flag if the buffer is shared with a cache (issue #16).
- Batched ranges: the shape of `cuFileBatchIOSubmit` (array of `CUfileIOParams_t` with file offset,
  device buffer offset, size) matches `fsfast-core::ByteRange` lists after `coalesce_ranges`. For
  object stores (S3/GCS/Azure/HTTP) GDS does not apply: read into pinned host buffers with the
  existing `fsfast-engine` parallel ranged reads and copy with `cudaMemcpyAsync`; KvikIO's compat
  mode and `RemoteFile` are the reference design for that path (kvikio-runtime-settings.rst).
- GDS needs 4 KiB-aligned file offsets/buffers for the direct path and registered buffers
  (`cuFileBufRegister`) for best throughput; unaligned I/O falls back to bounce buffers (see the
  cached overview/design guides).
- Decompression: nvCOMP's low-level batched API takes arrays of device pointers/sizes per chunk and
  returns per-chunk statuses — one fsfast range per chunk maps directly. BigWig data blocks are
  zlib-compressed (per the UCSC BigWig format, not included here), and bigwig-loader decodes them on
  GPU; check whether nvCOMP's Deflate codec accepts the zlib wrapper or the 2-byte header/4-byte
  Adler-32 trailer must be stripped per range ("Compatibility with existing Deflate/zlib-compressed
  data" in nvcomp-algorithm_selection.md).
- No fsspec reference implementation exists; the nearest Python references are KvikIO
  (`kvikio.CuFile`, `kvikio.RemoteFile`) and CuPy/PyTorch `from_dlpack`.
