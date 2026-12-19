# Running the S3 and GCS suites against the real services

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

Credentials do not belong in options, files of this repository or logs. Give
the bucket a lifecycle rule that deletes objects and unfinished uploads after
a day, for runs that are interrupted.
