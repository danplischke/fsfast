# Objects: compose  |  Cloud Storage  |  Google Cloud Documentation

<!-- Source: https://cloud.google.com/storage/docs/json_api/v1/objects/compose (markdown variant https://cloud.google.com/storage/docs/json_api/v1/objects/compose.md), retrieved 2026-12-17. Page content licensed under CC BY 4.0 (page footer); code samples Apache-2.0. -->

Concatenates a list of existing objects into a new object in the same bucket.

If the source objects are meant to be temporary, you can hard delete the source objects as
part of the composition process. If you don't delete the source objects during the composition
process, the source objects are unaffected.

For a general discussion of object composition, see [Composite objects](https://docs.cloud.google.com/storage/docs/composite-objects.md.txt), and for
tool-specific guides to performing a composition, see [Compose objects](https://docs.cloud.google.com/storage/docs/composing-objects.md.txt).

## Required permissions

The authenticated user must have the `storage.objects.create` and
`storage.objects.get` IAM permissions to use this method. The authenticated user must also have the following permissions in the specified scenarios:

- `storage.objects.delete`: If the new composite object overwrites an existing object.
- `storage.objects.setRetention`: If the request body includes the `retention` property.
- `storage.objects.createContext`: If the request body includes a non-empty `destination.contexts.custom` property.
- `storage.objects.dropContexts`: If the `dropContextGroups` parameter is used.

## Request

### HTTP request

```
POST https://storage.googleapis.com/storage/v1/b/bucket/o/destinationObject/compose
```

In addition to [standard query parameters](https://docs.cloud.google.com/storage/docs/json_api/v1/parameters.md.txt#query),
the following query parameters apply to this method.

To see an example of how to include query parameters in a request, see the
[JSON API Overview](https://docs.cloud.google.com/storage/docs/json_api.md.txt#query_parameters) page.

### Parameters

| Parameter name | Value | Description |
|---|---|---|
| **Path parameters** |||
| `bucket` | `string` | Name of the bucket containing the source objects. The destination object is stored in this bucket. |
| `destinationObject` | `string` | Name of the new object. For information about how to URL encode object names to be path safe, see [Encoding URI path parts](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt#encoding). |
| **Optional query parameters** |||
| `destinationPredefinedAcl` | `string` | Apply a predefined set of access controls to the destination object. <br /> Acceptable values are: - `authenticatedRead`: Object owner gets `OWNER` access, and `allAuthenticatedUsers` get `READER` access. - `bucketOwnerFullControl`: Object owner gets `OWNER` access, and project team owners get `OWNER` access. - `bucketOwnerRead`: Object owner gets `OWNER` access, and project team owners get `READER` access. - `private`: Object owner gets `OWNER` access. - `projectPrivate`: Object owner gets `OWNER` access, and project team members get access according to their roles. - `publicRead`: Object owner gets `OWNER` access, and `allUsers` get `READER` access. If `iamConfiguration.uniformBucketLevelAccess.enabled` is set to `true`, requests that include this parameter fail with a `400 Bad Request` response. |
| `dropContextGroups` | `string` | Specifies which groups of [object contexts](https://docs.cloud.google.com/storage/docs/object-contexts.md.txt) from the source objects should be dropped on the destination object during the compose operation. The accepted value is `custom`, which discards all object contexts. |
| `ifGenerationMatch` | `long` | Makes the operation conditional on there being a live destination object with a generation number that matches the given value. Setting `ifGenerationMatch` to 0 makes the operation succeed only if there is no live destination object. |
| `ifMetagenerationMatch` | `long` | Makes the operation conditional on there being a live destination object with a metageneration number that matches the given value. |
| `kmsKeyName` | `string` | [Resource name of the Cloud KMS key](https://docs.cloud.google.com/kms/docs/resource-hierarchy.md.txt#retrieve_resource_id) that will be used to encrypt the composed object. If not specified, the request uses the bucket's default Cloud KMS key, if any, or else it uses [standard Cloud Storage encryption](https://docs.cloud.google.com/storage/docs/encryption/default-keys.md.txt). |
| **Optional extension headers** |||
| `X-Goog-Encryption-Algorithm` | `string` | The encryption algorithm to use, which must be `AES256`. Used when encrypting the composed object with a [customer-supplied encryption key](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). |
| `X-Goog-Encryption-Key` | `string` | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of your AES-256 encryption key. Used when encrypting the composed object with a [customer-supplied encryption key](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). |
| `X-Goog-Encryption-Key-Sha256` | `string` | An [RFC 4648](https://datatracker.ietf.org/doc/html/rfc4648#section-4) Base64-encoded string of the SHA256 hash of your encryption key. Used when encrypting the composed object with a [customer-supplied encryption key](https://docs.cloud.google.com/storage/docs/encryption/customer-supplied-keys.md.txt). |

### Request body

In the request body, supply data with the following structure:

```
{
  "kind": "storage#composeRequest",
  "sourceObjects": [
    {
      "name": "string",
      "generation": "long",
      "objectPreconditions": {
        "ifGenerationMatch": "long"
      }
    }
  ],
  "destination": objects Resource,
  "deleteSourceObjects": boolean
}
```

| Property name | Value | Description | Notes |
|---|---|---|---|
| `kind` | `string` | The kind of item this is. |   |
| `deleteSourceObjects` | `boolean` | Whether to hard delete the source objects. The default is `false`. | writable |
| `destination` | `nested object` | Properties of the resulting object. | writable |
| `sourceObjects[]` | `list` | The list of source objects that will be concatenated into a single object. This list can contain up to 32 source objects. |   |
| `sourceObjects[].name` | `string` | The source object's name. All source objects must reside in the same bucket and use the same [storage class](https://docs.cloud.google.com/storage/docs/storage-classes.md.txt). | writable |
| `sourceObjects[].generation` | `long`^1^ | The generation of this object to use as the source. | writable |
| `sourceObjects[].objectPreconditions` | `object` | Conditions that must be met for this operation to execute. |   |
| `sourceObjects[].objectPreconditions.ifGenerationMatch` | `long`^1^ | Only perform the composition if the generation of the source object that would be used matches this value. If this value and a generation are both specified, they must be the same value or the call will fail. | writable |

^1^ This property is a string formatted as the specified value type.

## Response

If successful, this method returns an [object
resource](https://docs.cloud.google.com/storage/docs/json_api/v1/objects#resource) in the response body, with the `owner` and `acl`
properties omitted.

For information about status and error codes returned by this API, see the
[reference page](https://docs.cloud.google.com/storage/docs/json_api/v1/status-codes.md.txt).

## Try it!


Use the APIs Explorer below to call this method on live data and see the response.