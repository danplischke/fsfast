# Signed URLs  |  Cloud Storage  |  Google Cloud Documentation

<!-- Source: https://cloud.google.com/storage/docs/access-control/signed-urls (markdown variant https://cloud.google.com/storage/docs/access-control/signed-urls.md), retrieved 2026-12-17. Page content licensed under CC BY 4.0 (page footer); code samples Apache-2.0. -->

This page provides an overview of signed URLs, which use [signatures](https://docs.cloud.google.com/storage/docs/authentication/signatures.md.txt) to give
time-limited access to a specific Cloud Storage resource. Anyone in
possession of the signed URL can use it while it's active, regardless of whether
they have a valid account. To learn how to create a signed URL, see
[V4 Signing Process with Cloud Storage Tools](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-with-helpers.md.txt) and
[V4 Signing Process with Your Own Program](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-manually.md.txt). To learn about other ways of
controlling access to buckets and objects, see [Overview of Access Control](https://docs.cloud.google.com/storage/docs/access-control.md.txt).

> [!IMPORTANT]
> **Important:** Signed URLs can only be used to access resources in Cloud Storage through [XML API endpoints](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt).

## Overview

A *signed URL* is a URL that provides limited permission and time to make a
request. Signed URLs contain authentication information, including a
[signature](https://docs.cloud.google.com/storage/docs/authentication/signatures.md.txt), in their query string, which allows users without credentials
to perform specific actions on a resource.

- When you generate a signed URL, you must specify an account that has
  sufficient permission to make the request that the signed URL will make.

  - In most cases, the account is a [service account](https://docs.cloud.google.com/iam/docs/service-account-overview.md.txt).

  - In cases where you create your own program to generate signed URLs, it's
    possible to use a user account, if it has an associated [HMAC key](https://docs.cloud.google.com/storage/docs/authentication/hmackeys.md.txt).

After you generate a signed URL, anyone who possesses it can use the signed URL
to perform specified actions, such as reading an object, within a specified
period of time.

### When should you use a signed URL?

In some scenarios, you might not want to require your users to have their own
account in order to access Cloud Storage, but you still want to control
access using your application-specific logic. The typical way to address this
use case is to provide a signed URL to a user, which gives the user read,
write, or delete access to that resource for a limited time. You specify an
expiration time when you create the signed URL. Anyone who knows the URL can
access the resource until the expiration time for the URL is reached or the key
used to sign the URL is rotated.

The most common uses for signed URLs are uploads and downloads, because in such
requests, object data moves between requesters and Cloud Storage. In
most other cases, such as copying objects, composing objects, deleting objects,
or editing metadata, creating a signed URL and giving it to someone to use is an
unnecessary extra step. Instead, you should consider a design in which the
entity responsible for creating the signed URL directly makes the desired
request to Cloud Storage.

### Signed URL example

The following is an example of a signed URL that was created following the V4
signing process with service account authentication:

```
https://storage.googleapis.com/example-bucket/cat.jpeg?X-Goog-Algorithm=
GOOG4-RSA-SHA256&X-Goog-Credential=example%40example-project.iam.gserviceaccount.com
%2F20181026%2Fus-central1%2Fstorage%2Fgoog4_request&X-Goog-Date=20181026T18
1309Z&X-Goog-Expires=900&X-Goog-SignedHeaders=host&X-Goog-Signature=247a2aa45f16
9edf4d187d54e7cc46e4731b1e6273242c4f4c39a1d2507a0e58706e25e3a85a7dbb891d62afa849
6def8e260c1db863d9ace85ff0a184b894b117fe46d1225c82f2aa19efd52cf21d3e2022b3b868dc
c1aca2741951ed5bf3bb25a34f5e9316a2841e8ff4c530b22ceaa1c5ce09c7cbb5732631510c2058
0e61723f5594de3aea497f195456a2ff2bdd0d13bad47289d8611b6f9cfeef0c46c91a455b94e90a
66924f722292d21e24d31dcfb38ce0c0f353ffa5a9756fc2a9f2b40bc2113206a81e324fc4fd6823
a29163fa845c8ae7eca1fcf6e5bb48b3200983c56c5ca81fffb151cca7402beddfc4a76b13344703
2ea7abedc098d2eb14a7
```

This signed URL provided access to read the object `cat.jpeg` in the bucket
`example-bucket`. The query parameters that make this a signed URL are:

- `X-Goog-Algorithm`: The algorithm used to sign the URL.

- `X-Goog-Credential`: Information about the credentials used to create the
  signed URL.

- `X-Goog-Date`: The date and time the signed URL became usable, in the
  [ISO 8601](https://en.wikipedia.org/wiki/ISO_8601) basic format `YYYYMMDD'T'HHMMSS'Z'`.

- `X-Goog-Expires`: The length of time the signed URL remained valid, measured
  in seconds from the value in `X-Goog-Date`. In this example the Signed URL
  expires in 15 minutes. The longest expiration value is 604800 seconds (7
  days).

- `X-Goog-SignedHeaders`: Headers that had to be included as part of any request
  that used the signed URL.

- `X-Goog-Signature`: The authentication string that allowed requests using
  this signed URL to access `cat.jpeg`.

## Using signed URLs with resumable uploads

Generally, creating signed URLs for [resumable uploads](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt) is unnecessary,
because after the request to [initiate the upload](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads.md.txt#initiate-session), subsequent `PUT`
requests to upload the object data use a *session URI* , which acts as an
authentication token. This means that `PUT` requests don't use any signed URLs.

While you can create and use a signed URL for the initial `POST` request to
initiate the upload, in most cases the server can initiate the resumable upload
instead. The server then sends the session URI to the client to perform the
upload. This avoids the complexity of having the server create a signed URL, as
well as the complexity of having the client handle the signed URL and initiate
the resumable upload.

Like signed URLs, a session URI can be used by anyone in possession of it to
upload data. Be sure to transmit the session URI over HTTPS when giving it to
a client.

> [!NOTE]
> **Note:** You might want to use signed URLs with resumable uploads if your server and client are in geographically distant places, because resumable uploads are [pinned to the region of the initial request](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt#upload-performance). Using a signed URL for the initial `POST` request is one way to ensure the upload is initiated from the client's location.

## Signed URL considerations

When working with signed URLs, keep in mind the following:

- Signed URLs can only be used to access Cloud Storage resources through
  [XML API endpoints](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt).

- When specifying credentials, it is recommended that you identify your service
  account by using its email address; however, use of the service account
  ID is also supported.

## Canonical requests

Signed URLs use [canonical requests](https://docs.cloud.google.com/storage/docs/authentication/canonical-requests.md.txt) as part of the information encoded in
their `X-Goog-Signature` query string parameter. When you
[make a signed URL with Cloud Storage tools](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-with-helpers.md.txt), the required canonical
request is created and incorporated automatically. However, when you
[make a signed URL with your own program](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-manually.md.txt), you need to define the canonical
request yourself and use it to [create a signature](https://docs.cloud.google.com/storage/docs/authentication/creating-signatures.md.txt).

## Credential scope

The [credential scope](https://docs.cloud.google.com/storage/docs/authentication/signatures.md.txt#credential-scope) appears in both the string-to-sign and the
`X-Goog-Credential` query string parameter.

## What's next

- [Create a signed URL with Cloud Storage tools](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-with-helpers.md.txt) such as client libraries or the Google Cloud CLI.
- [Create a signed URL with your own program](https://docs.cloud.google.com/storage/docs/access-control/signing-urls-manually.md.txt).
- Learn more about [Canonical requests](https://docs.cloud.google.com/storage/docs/authentication/canonical-requests.md.txt).
- Learn more about [Signatures](https://docs.cloud.google.com/storage/docs/authentication/signatures.md.txt).