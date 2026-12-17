# Object uploads  |  Cloud Storage  |  Google Cloud Documentation

<!-- Source: https://cloud.google.com/storage/docs/uploads-downloads (markdown variant https://cloud.google.com/storage/docs/uploads-downloads.md), retrieved 2026-12-17. Page content licensed under CC BY 4.0 (page footer); code samples Apache-2.0. -->

# Uploads and downloads

This page discusses concepts related to uploading and downloading objects. You
can upload and store any MIME type of data up to 5 TiB in size.

## Uploads

You can send upload requests to Cloud Storage in the following ways:

- **Single-request upload** . An upload method where an object is uploaded
  as a single request. Use this if the file is [small enough](https://docs.cloud.google.com/storage/docs/uploads-downloads#size) to
  upload in its entirety if the connection fails. See
  [Upload object from file](https://docs.cloud.google.com/storage/docs/uploading-objects) or [Upload object from memory](https://docs.cloud.google.com/storage/docs/uploading-objects-from-memory) for guides to
  single-request uploads.

  - [**JSON API multipart upload**](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/insert). An upload method that lets you upload both object data and its metadata in a single request. The XML API, however, allows setting object metadata in all types of uploads.

  > [!NOTE]
  > **Note:** JSON API multipart uploads are an implementation detail when you use high-level libraries to construct HTTP requests.

- [**Resumable upload**](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads). An upload method that provides a more reliable
  transfer, which is especially important with large files. Resumable uploads
  are a good choice for most applications, since they also work for small files
  at the cost of one additional HTTP request per upload. You can also use
  resumable uploads to perform streaming transfers, which lets you upload
  an object of unknown size.

- [**XML API multipart upload**](https://docs.cloud.google.com/storage/docs/multipart-uploads). An upload method that is compatible with
  Amazon S3 multipart uploads. Files are uploaded in parts and assembled into
  a single object with the final request. XML API multipart uploads allow you to
  upload the parts in parallel, potentially reducing the time to complete the
  overall upload.

Using these basic upload types, more advanced upload strategies are possible:

- [**Parallel composite upload**](https://docs.cloud.google.com/storage/docs/parallel-composite-uploads). An upload strategy in which you chunk a
  file and upload the chunks in parallel. Unlike XML API multipart uploads,
  parallel composite uploads use the compose operation, and the
  final object is stored as a composite object.

- [**Streaming upload**](https://docs.cloud.google.com/storage/docs/streaming-uploads). An upload method that lets you upload data without
  requiring that the data first be saved to a file, which is useful when you
  don't know the total size of the upload at the start of the upload.

- **Chunked transfer encoding upload** . A single-request upload that
  includes the header `Transfer-Encoding: chunked`, allowing the upload to be
  sent in multiple, sequential chunks of data.

> [!NOTE]
> **Note:** If you upload a file with the same name as an existing object in your Cloud Storage bucket, the existing object is overwritten. To keep earlier versions of the object, [enable Object Versioning](https://docs.cloud.google.com/storage/docs/using-object-versioning).

### Upload size considerations

When choosing whether to use a single-request upload instead of a resumable
upload or XML API multipart upload, consider the amount of time that you're
willing to lose should a network failure occur and you need to restart the
upload from the beginning. For faster connections, your cutoff size can
typically be larger.

For example, say you're willing to tolerate 30 seconds of lost time:

- If you upload from a local system with an average upload speed of 8 Mbps, you
  can use single-request uploads for files as large as 30 MB.

- If you upload from an in-region service that averages 500 Mbps for its upload
  speed, the cutoff size for files is almost 2 GB.

## Downloads

All downloads from Cloud Storage have the same basic behavior: an
HTTP or HTTPS `GET` request that can include an optional `Range` header, which
defines a specific portion of the object to download.

Using this basic download behavior, you can resume interrupted downloads, and
you can utilize more advanced download strategies, such as
[sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads) and [streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads).

## Support per tool

### Console

You can perform the following types of upload and downloads when using the
Google Cloud console:

- [Single-request uploads](https://docs.cloud.google.com/storage/docs/uploading-objects), with [resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior) automatically managed on your behalf
- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects), typically [authenticated browser downloads](https://docs.cloud.google.com/storage/docs/request-endpoints#cookieauth)

### Command line

You can perform the following types of uploads and downloads when using
the Google Cloud CLI:

- [Single-request uploads](https://docs.cloud.google.com/storage/docs/uploading-objects), with [resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior) automatically managed on your behalf
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [Parallel composite uploads](https://docs.cloud.google.com/storage/docs/parallel-composite-uploads#behavior)
- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)

### Client libraries

### C++

You can perform the following types of uploads and downloads when using the
C++ client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- [Single-request and resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [Parallel composite uploads](https://googleapis.dev/cpp/google-cloud-storage/latest/namespacegoogle_1_1cloud_1_1storage.html#a7d0262bd98e8d193841fda3c97567ec9)

### C#

You can perform the following types of uploads and downloads when using the
C# client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- [Single-request and resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)

### Go

You can perform the following types of uploads and downloads when using the
Go client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- Single-request and resumable uploads, [depending on file size](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)

### Java

You can perform the following types of uploads and downloads when using the
Java client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- [Single-request and resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [Parallel composite uploads](https://docs.cloud.google.com/storage/docs/parallel-composite-uploads#behavior)

### Node.js

You can perform the following types of uploads and downloads when using the
Node.js client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- [Single-request and resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [XML API multipart uploads](https://docs.cloud.google.com/storage/docs/multipart-uploads)

### PHP

You can perform the following types of uploads and downloads when using the
PHP client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)
- [Single-request and resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)

### Python

You can perform the following types of uploads and downloads when using the
Python client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- Single-request and resumable uploads, [depending on file size](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)
- [XML API multipart uploads](https://docs.cloud.google.com/storage/docs/multipart-uploads)

### Ruby

You can perform the following types of upload and download when using the
Ruby client library:

- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads#behavior)

### Terraform

You can perform [single-request uploads](https://docs.cloud.google.com/storage/docs/uploading-objects) when using Terraform.
Resumable uploads occur automatically when the file being uploaded is
larger than 16 MiB.

### REST APIs

### JSON API

You can perform the following types of uploads and downloads when using
the JSON API:

- [Single-request uploads](https://docs.cloud.google.com/storage/docs/uploading-objects)
- [Resumable uploads](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads)
- [Chunked transfer encoding uploads](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters#transferencoding)
- [Parallel composite uploads](https://docs.cloud.google.com/storage/docs/parallel-composite-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)

### XML API

You can perform the following types of uploads and downloads when using
the XML API:

- [Single-request uploads](https://docs.cloud.google.com/storage/docs/uploading-objects)
- [XML API multipart uploads](https://docs.cloud.google.com/storage/docs/multipart-uploads)
- [Resumable uploads](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads)
- [Chunked transfer encoding uploads](https://docs.cloud.google.com/storage/docs/xml-api/reference-headers#chunked)
- [Parallel composite uploads](https://docs.cloud.google.com/storage/docs/parallel-composite-uploads#behavior)
- [Streaming uploads](https://docs.cloud.google.com/storage/docs/streaming-uploads)
- [Simple downloads](https://docs.cloud.google.com/storage/docs/downloading-objects)
- [Sliced object downloads](https://docs.cloud.google.com/storage/docs/sliced-object-downloads)
- [Streaming downloads](https://docs.cloud.google.com/storage/docs/streaming-downloads)

If you use REST APIs to upload and download, see [Request endpoints](https://docs.cloud.google.com/storage/docs/request-endpoints) for
a complete discussion on the request endpoints you can use.

## What's next

- [Transfer objects from your Compute Engine instance](https://docs.cloud.google.com/compute/docs/instances/transfer-files#gcstransfer).
- [Make your data publicly accessible](https://docs.cloud.google.com/storage/docs/access-control/making-data-public).
- [View and edit your object metadata](https://docs.cloud.google.com/storage/docs/viewing-editing-metadata).
- Learn how to [transfer data to Cloud Storage using Storage Transfer Service](https://docs.cloud.google.com/storage-transfer/docs/create-transfers).