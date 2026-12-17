# HDFS: specifications

Retrieved 2026-12-17. Used by: planned `fsfast-hdfs` crate wrapping the `hdfs-native` crate (docs/PLAN.md §5), plus WebHDFS for parity with fsspec's `webhdfs`. Hadoop docs and protos are pinned to Hadoop 3.5.0 (tag `rel/release-3.5.0`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| webhdfs-rest-api.md | WebHDFS REST API (all ops, JSON schemas, auth, redirects to datanodes) | https://hadoop.apache.org/docs/r3.5.0/hadoop-project-dist/hadoop-hdfs/WebHDFS.html | Apache-2.0 |
| hdfs-architecture.md | HDFS architecture: namenode/datanode, blocks, replication, data flow | https://hadoop.apache.org/docs/r3.5.0/hadoop-project-dist/hadoop-hdfs/HdfsDesign.html | Apache-2.0 |
| hdfs-erasure-coding.md | HDFS erasure coding (striped block groups, policies) | https://hadoop.apache.org/docs/r3.5.0/hadoop-project-dist/hadoop-hdfs/HDFSErasureCoding.html | Apache-2.0 |
| hdfs-ha-qjm.md | NameNode HA with QJM (overview; client failover config `dfs.nameservices`, `dfs.ha.namenodes.*`) | https://hadoop.apache.org/docs/r3.5.0/hadoop-project-dist/hadoop-hdfs/HDFSHighAvailabilityWithQJM.html | Apache-2.0 |
| README-hdfs-native.md | hdfs-native crate README: supported operations, Kerberos/token/encryption support, supported Hadoop config keys | https://github.com/Kimahriman/hdfs-native/blob/8c6e841af4d5c94c7e247c37bb665f574937d12a/README.md | Apache-2.0 |
| proto/ClientNamenodeProtocol.proto | Client to NameNode RPC service (getFileInfo, getListing, getBlockLocations, create, addBlock, complete, ...) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/ClientNamenodeProtocol.proto | Apache-2.0 |
| proto/HAServiceProtocol.proto | HA service state messages imported by ClientNamenodeProtocol (hadoop-common) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-common-project/hadoop-common/src/main/proto/HAServiceProtocol.proto | Apache-2.0 |
| proto/IpcConnectionContext.proto | IPC connection context (user, protocol) (hadoop-common) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-common-project/hadoop-common/src/main/proto/IpcConnectionContext.proto | Apache-2.0 |
| proto/ProtobufRpcEngine2.proto | RequestHeaderProto wrapping each protobuf RPC call (hadoop-common) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-common-project/hadoop-common/src/main/proto/ProtobufRpcEngine2.proto | Apache-2.0 |
| proto/RpcHeader.proto | Hadoop IPC RPC request/response headers, SASL negotiation (hadoop-common) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-common-project/hadoop-common/src/main/proto/RpcHeader.proto | Apache-2.0 |
| proto/Security.proto | Delegation token messages (hadoop-common) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-common-project/hadoop-common/src/main/proto/Security.proto | Apache-2.0 |
| proto/acl.proto | ACL messages imported by ClientNamenodeProtocol | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/acl.proto | Apache-2.0 |
| proto/datatransfer.proto | Client/DataNode data transfer protocol (OpReadBlock, OpWriteBlock, packet headers, checksums, SASL) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/datatransfer.proto | Apache-2.0 |
| proto/encryption.proto | Encryption zone messages | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/encryption.proto | Apache-2.0 |
| proto/erasurecoding.proto | Erasure coding policy RPCs/messages | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/erasurecoding.proto | Apache-2.0 |
| proto/hdfs.proto | Shared HDFS types (HdfsFileStatusProto, LocatedBlocksProto, ExtendedBlockProto, EC policies) | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/hdfs.proto | Apache-2.0 |
| proto/inotify.proto | inotify event messages | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/inotify.proto | Apache-2.0 |
| proto/xattr.proto | Extended attribute messages | https://github.com/apache/hadoop/blob/rel/release-3.5.0/hadoop-hdfs-project/hadoop-hdfs-client/src/main/proto/xattr.proto | Apache-2.0 |

## Not committed (fetch with scripts/fetch-specs.sh)
None: everything here is redistributable.

## Notes for implementers
- The plan is to wrap `hdfs-native`; the protos here are for understanding and debugging its behaviour (and the wire format if we ever need something it lacks), not for re-implementing the RPC layer. Check README-hdfs-native.md "Supported HDFS features" before promising an operation, and pin the crate version (crates.io had 0.16.0 when this was retrieved).
- Ranged reads: native HDFS reads go block by block via `getBlockLocations` (ClientNamenodeProtocol) then `OpReadBlock` (datatransfer.proto) to a datanode; for EC files the reads are striped across a block group (hdfs-erasure-coding.md). In WebHDFS, `op=OPEN&offset=&length=` answers with a 307 redirect to a datanode; `noredirect=true` returns the location as JSON instead.
- Listing and metadata: native `getListing` pages with `startAfter`; WebHDFS has `LISTSTATUS` and the paged `LISTSTATUS_BATCH`. `FileStatus` JSON (type, length, modificationTime, permission, owner, group, replication, blockSize) is the shape fsspec's webhdfs uses for `info()`.
- Auth: Kerberos (SASL GSSAPI over Hadoop IPC, SPNEGO for WebHDFS), delegation tokens, or simple auth (`user.name=`). HA: clients read `dfs.nameservices`/`dfs.ha.namenodes.<ns>`/`dfs.namenode.rpc-address.<ns>.<nn>` and fail over on StandbyException (hdfs-ha-qjm.md).
- Reference implementations: fsspec `webhdfs` (`.venv/lib/python3.13/site-packages/fsspec/implementations/webhdfs.py`, option names `host`, `port`, `kerberos`, `token`, `user`, `proxy_to`, `use_https`, ...) and fsspec `arrow.py` (`HadoopFileSystem` over pyarrow/libhdfs, protocol `hdfs`). hdfs-native also ships its own fsspec class (`hdfs_native.fsspec`, Python package not installed in .venv).
