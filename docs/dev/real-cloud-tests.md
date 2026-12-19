# Running the cloud suites against the real services

The integration tests of `fsfast-s3` and `fsfast-gcs` normally run against
local servers and create a bucket per test. Given an existing bucket, they run
against the real service instead, each below a prefix of its own that it
deletes again. The identity needs to list, read, write and delete objects in
that one bucket and nothing else; the checks that create, list or delete
buckets are left out.

S3 takes credentials and region from the usual places:

```bash
AWS_PROFILE=<profile> FSFAST_TEST_S3_BUCKET=<bucket> cargo test -p fsfast-s3 --test rustfs
```

GCS takes a short-lived token, here of an impersonated service account:

```bash
FSFAST_TEST_GCS_TOKEN=$(gcloud auth print-access-token --impersonate-service-account=<account>) FSFAST_TEST_GCS_BUCKET=<bucket> cargo test -p fsfast-gcs --test conformance --test emulator
```

Azure needs no variant of its own: the tests take a connection string and
create containers, so give them a storage account that is used for nothing
else, and read its key into the environment for the run only. Failing
assertions may print options, so keep the output out of shared logs:

```bash
export FSFAST_TEST_AZURE_ACCOUNT=<account> FSFAST_TEST_AZURE_ENDPOINT=https://<account>.blob.core.windows.net
export FSFAST_TEST_AZURE_KEY=$(az storage account keys list -n <account> -g <group> --query '[0].value' -o tsv)
export FSFAST_TEST_AZURE_CONNECTION_STRING="DefaultEndpointsProtocol=https;AccountName=$FSFAST_TEST_AZURE_ACCOUNT;AccountKey=$FSFAST_TEST_AZURE_KEY;EndpointSuffix=core.windows.net"
cargo test -p fsfast-azure --test conformance --test azurite --test review
```

## Found on the real services

- **Azure** drops dots at the end of every path segment and turns `\` into
  `/`, also when they are escaped: `report.` is stored as `report`. Azurite
  keeps them. fsfast refuses to write, copy to, move or delete such a name
  (`InvalidInput`), because it would hit another blob; adlfs does not. Reading
  works as in adlfs. Not checked: accounts with a hierarchical namespace.
- **S3, GCS**: no difference (2026-12-19).

Credentials do not belong in options, files of this repository or logs. Give
the bucket a lifecycle rule that deletes objects and unfinished uploads after
a day, for runs that are interrupted.
