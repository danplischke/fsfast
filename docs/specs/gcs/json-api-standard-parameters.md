# HTTP headers and common query string parameters for JSON  |  Cloud Storage  |  Google Cloud Documentation

<!-- Source: https://cloud.google.com/storage/docs/json_api/v1/parameters (markdown variant https://cloud.google.com/storage/docs/json_api/v1/parameters.md), retrieved 2026-12-17. Page content licensed under CC BY 4.0 (page footer); code samples Apache-2.0. -->

The Cloud Storage API uses standard HTTP headers as well as
several extension (custom) HTTP headers. This page describes:

- All headers used by the JSON API
- The query parameters that apply to any JSON API request

See [specific methods](https://docs.cloud.google.com/storage/docs/json_api/v1.md.txt) for additional query string parameters not covered in
this page.

## HTTP headers and common query string parameters summary

The JSON API uses the following standard HTTP headers:

|---|---|---|
| [Authorization](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#authorization) [Cache-Control](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#cachecontrol) [Content-ID](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#contentid) [Content-Length](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#contentlength) [Content-Range](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#contentrange) | [Content-Type](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#contenttype) [Content-Transfer-Encoding](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#contenttransferencoding) [Date](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#date) [ETag](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#etag) [Expires](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#expires) | [If-Match](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#ifmatch) [If-None-Match](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#ifnonematch) [Location](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#location) [Range](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#range) [Transfer-Encoding](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#transferencoding) |

The JSON API uses the following extension (custom) HTTP headers:

|---|---|---|
| [X-Goog-Allowed-Resources](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogallowedresources) [X-Goog-Content-Length-Range](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogcontentlengthrange) [X-Goog-Copy-Source-Encryption-Algorithm](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogcopysourceencryptionalgorithm) [X-Goog-Copy-Source-Encryption-Key](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogcopysourceencryptionkey) [X-Goog-Copy-Source-Encryption-Key-Sha256](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogcopysourceencryptionkeysha256) [X-Goog-Custom-Audit-<var translate="no">KEY</var>](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogcustomaudit) | [X-Goog-Encryption-Algorithm](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogencryptionalgorithm) [X-Goog-Encryption-Key](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogencryptionkey) [X-Goog-Encryption-Key-Sha256](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogencryptionkeysha256) [X-Goog-Gcs-Idempotency-Token](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgooggcsidempotencytoken) [X-Goog-Meta-<var translate="no">KEY</var>](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogmeta) [X-Goog-Stored-Content-Encoding](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogstoredcontentencoding) | [X-Goog-Stored-Content-Length](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgoogstoredcontentlength) [X-Goog-User-Project](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xgooguserproject) [X-GUploader-UploadID](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xguploaderuploadid) [X-HTTP-Method-Override](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xhttpmethodoverride) [X-Upload-Content-Length](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xuploadcontentlength) [X-Upload-Content-Type](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#xuploadcontenttype) |

<br />

The JSON API uses the following query string parameters:

|---|---|
| [alt](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#alt) [callback](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#callback) [fields](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#fields) | [prettyPrint](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#pp) [quotaUser](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#quotaUser) [userProject](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#userProject) |

## Standard HTTP headers

#### Authorization

A request header that contains a string used to authenticate requests.

|---|---|
| Valid Values | The authentication identifier `Bearer` followed by a valid OAuth 2.0 token. |
| Example | `Authorization: Bearer EXAMPLE-SECRET-REDACTED-BY-FSFAST ... ` |
| Details | You must send an OAuth 2.0 token with every request that requires an OAuth scope. [OAuth 2.0](https://developers.google.com/identity/protocols/oauth2/index.html) is the only supported authorization protocol. To create a sample access token for testing, use the [OAuth 2.0 playground](https://developers.google.com/oauthplayground/). **Note:** If your requests are being routed through a proxy, you might need to check with your network administrator to ensure that required `Authorization` headers are not stripped out by the proxy. Without the `Authorization` header, you receive a `MissingSecurityHeader` error and your request is rejected. For more information about accessing Cloud Storage through a proxy server, see the [Troubleshooting topic](https://docs.cloud.google.com/storage/docs/troubleshooting.md.txt#proxy-server). For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7235#section-4.2). |

#### Cache-Control

A response header that indicates the caching directive for the request.

|---|---|
| Valid Values | Any valid cache-control value (see the [specification](https://datatracker.ietf.org/doc/html/rfc7234#section-5.2)). |
| Example | `Cache-Control: public, max-age=6000` |
| Details | Indicates if, and how, the response can be cached. When serving publicly accessible objects from Cloud Storage, the value for `Cache-Control` is determined by the [`Cache-Control` metadata](https://docs.cloud.google.com/storage/docs/metadata.md.txt#cache-control) set on the object. To be considered publicly accessible, permission to read the object's data must be available for `allUsers`. If an object is publicly accessible and you have not [set the object's `Cache-Control` metadata](https://docs.cloud.google.com/storage/docs/viewing-editing-metadata.md.txt#edit), Cloud Storage applies a `Cache-Control` setting of 3600 seconds. When serving an object via the JSON API that is not publicly accessible, Cloud Storage sets the response to `Cache-Control: no-cache`, regardless of the metadata settings for the object. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7234#section-5.2). |

#### Content-ID

An optional identifier in the part-header of a [multipart request](https://docs.cloud.google.com/storage/docs/batch.md.txt#details).

|---|---|
| Valid Values | An identifier that is unique within the parts of the request. |
| Example | `Content-ID: <b29c5de2-0db4-490b-b421-6a51b598bd22+1>` |
| Details | `Content-ID` is only used in the body of multipart (batch) requests and only as an identifier of requests within the body. If included, any response will have a matching `Content-ID` header in the corresponding part whose value will be `response-` followed by the originally supplied ID. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc2045#section-7). |

#### Content-Length

The length (in bytes) of the request or response body.

|---|---|
| Valid Values | Any value of zero or greater. |
| Example | `Content-Length: 1234` |
| Details | This is required for most POST and PUT commands used in uploading objects, except if you are using the header [`Transfer-Encoding: chunked`](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#transferencoding). When making the initial request of a [resumable upload](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt), this header should be set to the number of bytes provided in that specific request. For more information, see [Objects:insert](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/insert.md.txt). For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7230#section-3.3.2). |

#### Content-Range

A header used in some upload requests and download responses.

|---|---|
| Valid Values | Any contiguous range of bytes. |
| Example | `Content-Range: bytes 456-987/1234` |
| Details | When appearing in a response, the `Content-Range` header indicates the range of bytes being returned as a result of a request that included a [`Range`](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#range) header. When included as part of a [resumable upload](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt) request, `Content-Range` is used to query for the current position of the upload or as an indicator of the starting point of the block of data being uploaded in the current request. Byte ranges are inclusive; that is, `bytes 0-999` represent the first 1000 bytes in a file or object. For additional details, particularly regarding download responses, see the [specification](https://datatracker.ietf.org/doc/html/rfc7233#section-4.2). |

#### Content-Transfer-Encoding

A header used in some upload requests and download responses.

|---|---|
| Valid Values | An optional request and response header that indicates the type of encoding that has been applied to the message body. |
| Example | `Content-Transfer-Encoding: binary` |
| Details | This header specifies the encoding of a message body in a request. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc2045#section-6). |

#### Content-Type

The MIME type of the request or response.

|---|---|
| Valid Values | Any valid MIME type. |
| Example | `Content-Type: text/html` |
| Details | This is required for POST and PUT commands associated with uploading objects and granting permissions; however, this command can alternatively be included in the body of the request instead of as a header (for more information, see [Objects: insert](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/insert.md.txt)). When making the initial request of a [resumable upload](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt) that also includes metadata, use the Content-Type header to specify the metadata's data type. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-3.1.1.5). |

#### Date

The date and time of the request or response.

|---|---|
| Valid Values | A date and time represented in conventional HTTP format (see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-7.1.1.1)). |
| Example | `Date: Wed, 16 Jun 2010 11:11:11 GMT` |
| Details | For information about HTTP date formats, see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-7.1.1.2). |

#### ETag

A response header that contains the entity tag of the object being accessed.

|---|---|
| Valid Values | A string of characters enclosed by quotes. For more information, see [Object metadata](https://docs.cloud.google.com/storage/docs/metadata.md.txt#etags). |
| Example | `ETag: "39a59594290b0f9a30662a56d695b71d"` `ETag: "-CKicn4fknbUCEAE="` |
| Details | See the [specification](https://datatracker.ietf.org/doc/html/rfc7232#section-2.3). |

#### Expires

A response header indicating the time after which the response is considered stale.

|---|---|
| Valid Values | A date and time represented in conventional HTTP format (see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-7.1.1.1)). |
| Example | `Expires: Tue, 22 Jan 2013 18:56:00 GMT` |
| Details | See the [specification](https://datatracker.ietf.org/doc/html/rfc7234#section-5.3). |

#### If-Match

A request header that specifies an entity tag ([ETag](https://docs.cloud.google.com/storage/docs/metadata.md.txt#etags)).

|---|---|
| Valid Values | A valid entity tag. |
| Example | `If-Match: "881f7881ac1bc144a2672e45babb8839"` |
| Details | This header is supported for `GET` requests. This header is supported for all resources, including buckets, objects and ACLs. If the ETag you specify with this header is the same as the ETag for the requested resource, then the request proceeds normally. If the ETag you specify with this header is different from the ETag for the requested resource, then the request fails and Cloud Storage returns a [412 Precondition Failed](https://docs.cloud.google.com/storage/docs/json_api/v1/status-codes.md.txt#standardcodes) error code. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7232#section-3.1). |

#### If-None-Match

A request header that specifies an entity tag ([ETag](https://docs.cloud.google.com/storage/docs/metadata.md.txt#etags)).

|---|---|
| Valid Values | A valid entity tag. |
| Example | `If-None-Match: "881f7881ac1bc144a2672e45babb8839"` |
| Details | This header is supported for `GET` requests. This header is supported for all resources, including buckets, objects and ACLs. If the ETag you specify with this header is different than the ETag for the requested resource, then the request proceeds normally. If the ETag you specify with this header is the same as the ETag of the requested resource, then the request fails and Cloud Storage returns a [304 Not Modified](https://docs.cloud.google.com/storage/docs/json_api/v1/status-codes.md.txt#standardcodes) status code. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7232#section-3.2). |

#### Location

A response header providing a URI.

|---|---|
| Valid Values | Any valid URI. |
| Example | `Location: https://storage.googleapis.com/upload/storage/v1/b/example-bucket/o?uploadType=resumable&...` |
| Details | The `location` header is used for several purposes: - In response to initiating a resumable upload it provides you with a session URI for a resumable upload operation. - In response to a [Cookie-based authentication request](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt#cookieauth) it provides you with a unique web origin response URL for the request. - In response to a JSON API download request made at a URL other than \`www.googleapis.com/download\` it provides a redirect to the JSON API URL where the download can be made. For additional details, see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-7.1.2). |

#### Range

A request header indicating the range of bytes that you want returned, and a
response header indicating the range of bytes that have been uploaded to the
Cloud Storage system.

|---|---|
| Valid Values | A contiguous range of bytes. |
| Examples | `Range: bytes=0-1999` (first 2000 bytes) `Range: bytes=-2000` (last 2000 bytes) `Range: bytes=2000-` (from byte 2000 to end of file) |
| Details | When included as a header in a request for object data, only the specified range of bytes for the object gets returned, which is useful when downloading an object in parallel requests or when resuming an interrupted download. Multiple byte ranges in a single request are not accepted, and in [certain circumstances](https://docs.cloud.google.com/storage/docs/transcoding.md.txt#range) the `Range` request header is ignored. When returned as part of a response associated with a resumable upload, `Range` indicates the number of bytes currently uploaded. You can subsequently use this information to [continue the upload](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads.md.txt#resume-upload). Byte ranges are inclusive. For example, `bytes=0-999` represent the first 1000 bytes in a file or object. For more information about this header, see the [specification](https://datatracker.ietf.org/doc/html/rfc7233#section-3.1). |

## Extension (custom) HTTP headers

#### X-Goog-Allowed-Resources

A request header that restricts the resources the request is allowed to act on.

|---|---|
| Valid Values | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-5) Base64-encoded string of the [organization restriction definition](https://docs.cloud.google.com/resource-manager/docs/organization-restrictions/configure-organization-restrictions.md.txt#create_the_header). |
| Example | `X-Goog-Allowed-Resources: ewogInJlc291cmNlcyI6IFsib3JnYW5pemF0aW9ucy8xMjM0NTY3ODkiLCAib3JnYW5pemF0aW9ucy8xMDExMTIxMzE0Il0sCiAib3B0aW9ucyI6ICJzdHJpY3QiCn0K` |
| Details | This request header prevents a request from proceeding unless each resource in the request is within an organization specified by the header. For more information, see [Introduction to organization restrictions](https://docs.cloud.google.com/resource-manager/docs/organization-restrictions/overview.md.txt). |

#### Transfer-Encoding

A request and response header that specifies if transfer-encoding had been
applied to the message body.

|---|---|
| Valid Values | `chunked` |
| Example | `Transfer-Encoding: chunked` |
| Details | This header specifies if the message body of a request or response has been chunked. If it is, content is received or served in a series of chunks, with the final chunk having a length of zero. If you specify `Transfer-Encoding: Chunked`, you don't need to specify a `Content-Length`. This can be useful if you don't know the length of the message body in advance, such as when performing a streaming upload. For more details about Transfer-Encodings, see the [specification](https://datatracker.ietf.org/doc/html/rfc7230#section-3.3.1). For more details about chunked transfer encoding, see the [specification](https://datatracker.ietf.org/doc/html/rfc7230#section-4.1). |

#### X-Goog-Content-Length-Range

A `PUT` request header. When used, Cloud Storage only accepts the
request if the size of the request's content is within the header's specified range.

|---|---|
| Valid Values | A `MIN,MAX` pair |
| Example | `X-Goog-Content-Length-Range: 0,256` |
| Details | The values for content size are inclusive and given in bytes. If the size of the request's content is in the specified range, it is delivered as requested. If the size of the request's content is outside the specified range, the request fails and a `400 Bad Request` code is returned in the response. If the `X-Goog-Content-Length-Range` is used in a request other than `PUT`, the header is silently ignored. |

#### X-Goog-Custom-Audit-<var translate="no">KEY</var>

A request header that specifies [custom information to include in audit logs](https://docs.cloud.google.com/storage/docs/audit-logging.md.txt)
generated by Cloud Audit Logs.

|---|---|
| Valid Values | A string of characters (1,200 maximum). |
| Examples | `X-Goog-Custom-Audit-User: user ID test 1` `X-Goog-Custom-Audit-Job: test-job-id-here` `X-Goog-Custom-Audit-Justification: Removed customer identity record at customer request` |
| Details | The X-Goog-Custom-Audit-<var translate="no">KEY</var> header can be used in any JSON API request. The <var translate="no">KEY</var> is a custom string that can contain up to 64 characters, including the `x-goog-custom-audit-` prefix. The <var translate="no">VALUE</var> is a custom string that can contain up to 1,200 characters. |

#### X-Goog-Encryption-Algorithm

A request and response header that specifies the encryption algorithm to use.

|---|---|
| Valid Values | `AES256` |
| Example | `X-Goog-Encryption-Algorithm: AES256` |
| Details | This request and response header is used when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). When used specifically in a rewrite operation, this header applies to the destination object. |

#### X-Goog-Encryption-Key

A request header that specifies an encryption key.

|---|---|
| Valid Values | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of a valid AES-256 encryption key |
| Example | `X-Goog-Encryption-Key: NwbyGGmcKAX4FxGpOERG2Ap33m5NVOgmXznSGTEvG0I=` |
| Details | This request header is used when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). When used specifically in a rewrite operation, this header applies to the destination object. |

#### X-Goog-Encryption-Key-Sha256

A request and response header that specifies the SHA256 hash of the encryption key.

|---|---|
| Valid Values | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of a valid SHA256 hash for an encryption key |
| Example | `X-Goog-Encryption-Key-Sha256: +eBzkZBt1Mj2CZx69L3c8yXoZB6DtRLlSvXMJB9JGIQ=` |
| Details | This request header is used when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). When used specifically in a rewrite operation, this header applies to the destination object. |

#### X-Goog-Gcs-Idempotency-Token

A request header used to provide
[idempotency support](https://docs.cloud.google.com/storage/docs/retry-strategy.md.txt#idempotency)
for retries.

|---|---|
| Valid Values | A string of characters |
| Example | `X-Goog-Gcs-Idempotency-Token: bhw7luyevr6GV83bau` |
| Details | The `X-Goog-Gcs-Idempotency-Token` header is an optional request header that you use to provide [idempotency support](https://docs.cloud.google.com/storage/docs/retry-strategy.md.txt#idempotency) for retries. This header is recommended for the following requests: - Requests that [move an object](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/move.md.txt) - Requests that [write object data](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/insert.md.txt) - Requests that [delete objects](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/delete.md.txt) - Requests that [mutate object metadata](https://docs.cloud.google.com/storage/docs/json_api/v1/objects/patch.md.txt) - Requests that initiate a long-running operation, such as a [folder rename](https://docs.cloud.google.com/storage/docs/json_api/v1/folders/rename.md.txt) This header is used to prevent a request from succeeding more than once. For example, a request can succeed twice if you retry a request after a broken connection, but the original request was still received and processed by Cloud Storage prior to the connection being broken. You should use a consistent value for the header when retrying a request, and you should use a unique value when trying different requests. If Cloud Storage receives a duplicate request with the same `X-Goog-Gcs-Idempotency-Token` value, in most cases the duplicate request is not processed, but instead Cloud Storage returns the response that would be returned for the original request. Note that this deduplication behavior is time-limited: you should retry requests within a minute of the failed request to get the deduplication behavior. |

#### X-Goog-Copy-Source-Encryption-Algorithm

A request and response header that specifies the encryption algorithm to use on the source
object when performing a rewrite.

|---|---|
| Valid Values | `AES256` |
| Example | `X-Goog-Copy-Source-Encryption-Algorithm: AES256` |
| Details | This request and response header is used in rewrite operations when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). This header applies to the source object used in the rewrite. |

#### X-Goog-Copy-Source-Encryption-Key

A request header that specifies an encryption key to use to decrypt the source object
when performing a rewrite.

|---|---|
| Valid Values | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of a valid AES-256 encryption key |
| Example | `X-Goog-Copy-Source-Encryption-Key: NwbyGGmcKAX4FxGpOERG2Ap33m5NVOgmXznSGTEvG0I=` |
| Details | This request header is used in rewrite operations when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). This header applies to the source object in the rewrite. |

#### X-Goog-Copy-Source-Encryption-Key-Sha256

A request and response header that specifies the SHA256 hash of the encryption key that is
used to decrypt the source object when performing a rewrite.

|---|---|
| Valid Values | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of a valid SHA256 hash for an encryption key. |
| Example | `X-Goog-Copy-Source-Encryption-Key-Sha256: +eBzkZBt1Mj2CZx69L3c8yXoZB6DtRLlSvXMJB9JGIQ=` |
| Details | This request header is in rewrite operations when you provide [customer-supplied encryption keys](https://docs.cloud.google.com/storage/docs/encryption.md.txt). This header applies to the source object in the rewrite. |

#### X-Goog-Meta-<var translate="no">KEY</var>

A request header used to set
[custom metadata](https://docs.cloud.google.com/storage/docs/metadata.md.txt#custom-metadata) in the
final request of a [resumable
upload](https://docs.cloud.google.com/storage/docs/resumable-uploads).

|---|---|
| Valid Values | Any valid header name and value, with a maximum combined size of 8 KiB. |
| Example | `X-Goog-Meta-foo: bar` |
| Details | The `X-Goog-Meta-` header is an optional header in the final request of a resumable upload. The `KEY` and the header's value are added to the custom metadata of the uploaded object. Any custom metadata set in the [initial request](https://docs.cloud.google.com/storage/docs/performing-resumable-uploads.md.txt#initiate-session) that uses the same `KEY` string is overwritten using the value provided in the `X-Goog-Meta-` header. Keys specified using the `X-Goog-Meta-` header are always added to the object's metadata using lowercase characters because HTTP headers are case-insensitive. |

#### X-Goog-Stored-Content-Encoding

A response header that indicates the content encoding value stored as part of
the [object's metadata](https://docs.cloud.google.com/storage/docs/metadata.md.txt). This value is independent of any [transcoding](https://docs.cloud.google.com/storage/docs/transcoding.md.txt)
that might be performed by the server during individual requests for the object.

|---|---|
| Valid Values | The content-encoding specified in the stored object's metadata or `identity`. |
| Example | `X-Goog-Stored-Content-Encoding: gzip` |
| Details | If the object has no stored metadata value for `content-encoding`, then the value of this header is `identity`. |

#### X-Goog-Stored-Content-Length

A response header that indicates the content length (in bytes) of the object as
stored in Cloud Storage, independent of any server-driven negotiation that
might occur for individual requests for the object.

|---|---|
| Valid Values | Any byte value of zero or greater. |
| Example | `X-Goog-Stored-Content-Length: 350` |
| Details | None |

#### X-Goog-User-Project

A request header that specifies a user project to bill for access charges associated with the request.

|---|---|
| Valid Values | The [Project ID](https://docs.cloud.google.com/docs/overview.md.txt#projects) for an existing Google Cloud project |
| Example | `X-Goog-User-Project: my-project` |
| Details | The project specified in the header is billed for charges associated with the request. This header is used, for example, when making requests to buckets that have [Requester Pays](https://docs.cloud.google.com/storage/docs/requester-pays.md.txt) enabled. Generally, JSON requests that require a project ID should supply one in the request URL with the `userProject` parameter instead of with the `X-Goog-User-Project` header. |

#### X-GUploader-UploadID

A response header returned for Cloud Storage requests.

|---|---|
| Valid Values | A string of characters. |
| Example | `X-GUploader-UploadID: ADPycdvYczN-TgGGp1mvqlCLVKg2m0Cp9niWTV2kc8MLJG6W6Xw7aPMYj1YU8Pxskb5C9lUM8hVEtBG6DubMif3xhXkgTpfhpg` |
| Details | The X-GUploader-UploadID header is a unique identifier provided in Cloud Storage responses. This value can be helpful when troubleshooting with Google Cloud support. |

#### X-HTTP-Method-Override

An alternative notation for sending PATCH commands.

|---|---|
| Valid Values | PATCH |
| Example | `X-HTTP-Method-Override: PATCH` |
| Details | The X-HTTP-Method-Override header can be sent with a POST command in order to make the command behave as a PATCH command. This is useful when your firewall does not allow explicit PATCH commands to be sent. |

#### X-Upload-Content-Length

A request header used in resumable uploads.

|---|---|
| Valid Values | Any value of 0 or greater. |
| Example | `X-Upload-Content-Length: 2000000` |
| Details | The X-Upload-Content-Length header is used in the initial request of a [resumable upload](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt). It specifies the total size in bytes of the object to be uploaded. If the length is unknown at the time of the request, the header can be omitted. |

#### X-Upload-Content-Type

A request header used in resumable uploads.

|---|---|
| Valid Values | Any valid MIME type (see the [specification](https://datatracker.ietf.org/doc/html/rfc7231#section-3.1.1.5)). |
| Example | `X-Upload-Content-Type: image/jpeg` |
| Details | The X-Upload-Content-Type header is used in the initial request of a [resumable upload](https://docs.cloud.google.com/storage/docs/resumable-uploads.md.txt). It specifies the MIME media type of the data that will be transferred in the resumable upload. If a MIME type is not specified in metadata or through this header, the object is served as [`application/octet-stream`](https://datatracker.ietf.org/doc/html/rfc2046#section-4.5.1). |

## Standard Query Parameters

Query string parameters that can be used in any JSON API request are shown in
the table below. Note that not all parameters apply to all requests. For
example, use of the `fields` parameter has no effect on `Delete` requests, since
the response body is empty. See [specific methods](https://docs.cloud.google.com/storage/docs/json_api/v1.md.txt) for additional query
string parameters.

In the examples of query parameters described in this section, the URIs are not
shown but are assumed to be relative to
`https://storage.googleapis.com/storage/v1/PATH_TO_RESOURCE`,
with the exception of object uploads and batched requests. For more information
about the URIs you should use when making requests to the JSON API, see
[Request endpoints](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt#json-api).

All parameters are optional except where noted.

| Parameter | Meaning | Notes |
|---|---|---|
| `alt` | Data format for the response. | - Valid values: `json`, `media` - Default value: `json` |
| `callback` | Callback function. | - Name of the JavaScript callback function that handles the response. - Used in JavaScript [JSON-P](http://en.wikipedia.org/wiki/JSONP) requests. |
| `fields` | Selector specifying a subset of fields to include in the response. | - For more information, see the [partial response](https://docs.cloud.google.com/storage/docs/json_api.md.txt#partial-response) documentation. - Use for better performance. |
| `prettyPrint` | Returns response with indentations and line breaks. | - Returns the response in a human-readable format if `true`. - Default value: `true`. - When this is `false`, it can reduce the response payload size, which might lead to better performance in some environments. |
| `quotaUser` | IP address of the end user for whom the API call is being made. | - Lets you enforce per-user quotas from a server-side application even in cases when the user's IP address is unknown. This can occur, for example, with applications that run cron jobs on App Engine on a user's behalf. - You can choose any arbitrary string that uniquely identifies a user, but it is limited to 40 characters. - Learn more about [capping your API usage](https://docs.cloud.google.com/apis/docs/capping-api-usage.md.txt). |
| `userProject` | The project to be billed for the request. | - Required for requests to buckets that have [Requester Pays](https://docs.cloud.google.com/storage/docs/requester-pays.md.txt) enabled. |

## What's next

- See an example [JSON API request](https://docs.cloud.google.com/storage/docs/creating-buckets.md.txt#json-api) used to create a Cloud Storage bucket.