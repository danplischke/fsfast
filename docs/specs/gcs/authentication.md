# Authenticate to Cloud Storage  |  Google Cloud Documentation

<!-- Source: https://cloud.google.com/storage/docs/authentication (markdown variant https://cloud.google.com/storage/docs/authentication.md), retrieved 2026-12-17. Page content licensed under CC BY 4.0 (page footer); code samples Apache-2.0. -->

This document describes how to authenticate to Cloud Storage programmatically. How
you authenticate to Cloud Storage depends on the interface you use to access the API
and the environment where your code is running.

- This page covers authentication that relies on OAuth 2.0 tokens. Cloud Storage requests made through the XML API support using either OAuth 2.0 tokens or [signatures](https://docs.cloud.google.com/storage/docs/authentication/signatures.md.txt) in a request's `Authorization` header.
- This page covers authentication that uses RSA keys as credentials. Cloud Storage requests made through the XML API support both RSA keys and [HMAC keys](https://docs.cloud.google.com/storage/docs/authentication/hmackeys.md.txt) as credentials.


For more information about Google Cloud authentication, see the
[Authentication methods](https://docs.cloud.google.com/docs/authentication.md.txt).

## API access


Cloud Storage supports programmatic access. You can access the API in
the following ways:

- [Client libraries](https://docs.cloud.google.com/storage/docs/authentication.md.txt#client-libraries)
- [Google Cloud CLI](https://docs.cloud.google.com/storage/docs/authentication.md.txt#gcloud)
- [REST](https://docs.cloud.google.com/storage/docs/authentication.md.txt#rest)

### Client libraries


The [Cloud Storage client libraries](https://docs.cloud.google.com/storage/docs/reference/libraries.md.txt) provide
high-level language support for authenticating to Cloud Storage
programmatically.


To authenticate calls to Google Cloud APIs, client libraries support
[Application Default Credentials (ADC)](https://docs.cloud.google.com/docs/authentication/application-default-credentials.md.txt);
the libraries look for credentials in a set of defined locations and use those credentials
to authenticate requests to the API. With ADC, you can make
credentials available to your application in a variety of environments, such as local
development or production, without needing to modify your application code.

### Google Cloud CLI


When you use the [gcloud CLI](https://docs.cloud.google.com/sdk/gcloud/reference/storage.md.txt) to access
Cloud Storage, you authenticate to Google Cloud as a principal, which
provides the credentials used by the gcloud CLI commands.


If your organization's security policies prevent user accounts from having the required
permissions, you can use [service account impersonation](https://docs.cloud.google.com/storage/docs/authentication.md.txt#sa-impersonation).

For more information, see
[Authenticate for the gcloud CLI](https://docs.cloud.google.com/sdk/docs/authenticate.md.txt).
For more information about using the gcloud CLI with Cloud Storage,
see [the gcloud CLI reference pages](https://docs.cloud.google.com/sdk/gcloud/reference/storage.md.txt).


### REST


You can authenticate to
[Cloud Storage APIs](https://docs.cloud.google.com/storage/docs/apis.md.txt#service-apis)
by using your [gcloud CLI credentials](https://docs.cloud.google.com/sdk/docs/authenticate.md.txt) or by
using
[Application Default Credentials](https://docs.cloud.google.com/docs/authentication/application-default-credentials.md.txt). For more information about authentication for REST
requests, see [Authenticate for using REST](https://docs.cloud.google.com/docs/authentication/rest.md.txt).

## User credentials and ADC for Cloud Storage


One way to provide credentials to ADC is to use the gcloud CLI to insert your
user credentials into a credential file. This file is placed on your local file system where
ADC can find it; ADC then uses the provided user credentials to authenticate requests. This
method is often used for local development.


If you use this method, you might encounter an authentication error when you try to
authenticate to Cloud Storage. For more information about this error and how
to address it, see
[User credentials not working](https://docs.cloud.google.com/docs/authentication/troubleshoot-adc.md.txt#user-creds-client-based).

## Set up authentication for Cloud Storage


How you set up authentication depends on the environment where your code is running.


The following options for setting up authentication are the most commonly used. For more
options and information about authentication, see
[Authentication methods](https://docs.cloud.google.com/docs/authentication.md.txt).

### For a local development environment


You can set up credentials for a local development environment in the following ways:

- [User credentials for client libraries or third-party tools](https://docs.cloud.google.com/storage/docs/authentication.md.txt#client-libs)
- [User credentials for REST requests from the command line](https://docs.cloud.google.com/storage/docs/authentication.md.txt#rest-requests)
- [Service account impersonation](https://docs.cloud.google.com/storage/docs/authentication.md.txt#sa-impersonation)

#### Client libraries or third-party tools


Set up
[Application Default Credentials (ADC)](https://docs.cloud.google.com/docs/authentication/application-default-credentials.md.txt)
in your local environment:

1.
   [Install](https://docs.cloud.google.com/sdk/docs/install) the Google Cloud CLI.

   After installation,
   [initialize](https://docs.cloud.google.com/sdk/docs/initializing) the Google Cloud CLI by running the following command:

   ```bash
   gcloud init
   ```


   If you're using an external identity provider (IdP), you must first
   [sign in to the gcloud CLI with your federated identity](https://docs.cloud.google.com/iam/docs/workforce-log-in-gcloud.md.txt).
2.

   If you're using a local shell, then create local authentication credentials for your user
   account:

   ```bash
   gcloud auth application-default login
   ```

   You don't need to do this if you're using Cloud Shell.

   > [!NOTE]
   >
   > **Note:** If the gcloud CLI prints a warning that your account
   > doesn't have the `serviceusage.services.use` permission, then some
   > gcloud CLI commands and client libraries might not work. Ask an
   > administrator to grant you the Service Usage Consumer IAM role
   > (`roles/serviceusage.serviceUsageConsumer`), then run the following command:
   >
   > ```bash
   > gcloud auth application-default set-quota-project PROJECT_ID
   > ```


   If an authentication error is returned, and you are using an external identity provider
   (IdP), confirm that you have
   [signed in to the gcloud CLI with your federated identity](https://docs.cloud.google.com/iam/docs/workforce-log-in-gcloud.md.txt).


   A sign-in screen appears. After you sign in, your credentials are stored in the
   [local credential file used by ADC](https://docs.cloud.google.com/docs/authentication/application-default-credentials.md.txt#personal).


For more information about working with ADC in a local environment, see
[Set up ADC for a local development environment](https://docs.cloud.google.com/docs/authentication/set-up-adc-local-dev-environment.md.txt).

#### REST requests from the command line


When you make a REST request from the command line,
you can use your gcloud CLI credentials by including
[`gcloud auth print-access-token`](https://docs.cloud.google.com/sdk/gcloud/reference/auth/print-access-token.md.txt)
as part of the command that sends the request.


The following example lists service accounts for the specified project. You can use the
same pattern for any REST request.


Before using any of the request data,
make the following replacements:

- <var translate="no">PROJECT_ID</var>: Your Google Cloud project ID.

To send your request, expand one of these options:

#### curl (Linux, macOS, or Cloud Shell)


Execute the following command:

```
curl -X GET \
     -H "Authorization: Bearer $(gcloud auth print-access-token)" \
     -H "x-goog-user-project: PROJECT_ID" \
     "https://iam.googleapis.com/v1/projects/PROJECT_ID/serviceAccounts"
```

#### PowerShell (Windows)


Execute the following command:

```
$cred = gcloud auth print-access-token
$headers = @{ "Authorization" = "Bearer $cred"; "x-goog-user-project" = "PROJECT_ID" }

Invoke-WebRequest `
    -Method GET `
    -Headers $headers `
    -Uri "https://iam.googleapis.com/v1/projects/PROJECT_ID/serviceAccounts" | Select-Object -Expand Content
```


For more information about authenticating using REST and gRPC, see
[Authenticate for using REST](https://docs.cloud.google.com/docs/authentication/rest.md.txt).
For information about the difference between your local ADC credentials and your
gcloud CLI credentials, see
[gcloud CLI authentication configuration and ADC configuration](https://docs.cloud.google.com/docs/authentication/provide-credentials-adc.md.txt#gcloud-credentials).

#### Service account impersonation


In most cases, you can use your user credentials to authenticate from a local development
environment. If that is not feasible, or if you need to test the permissions assigned to
a service account, you can use service account impersonation. You must have the
`iam.serviceAccounts.getAccessToken` permission, which is included in the
[Service Account Token Creator](https://docs.cloud.google.com/iam/docs/roles-permissions/iam.md.txt#iam.serviceAccountTokenCreator)
(`roles/iam.serviceAccountTokenCreator`) IAM role.


You can set up the gcloud CLI to use service account impersonation by using the
[`gcloud config set` command](https://docs.cloud.google.com/sdk/gcloud/reference/config.md.txt):

```bash
gcloud config set auth/impersonate_service_account SERVICE_ACCT_EMAIL
```


For select languages, you can use service account impersonation to create a local ADC file
for use by client libraries. This approach is supported only for the Go, Java, Node.js, and
Python client libraries---it is not supported for the other languages.
To set up a local ADC file with service account impersonation, use the
[`--impersonate-service-account` flag](https://docs.cloud.google.com/sdk/gcloud/reference.md.txt#--impersonate-service-account)
with the [`gcloud auth application-default login` command](https://docs.cloud.google.com/sdk/gcloud/reference/auth/application-default/login.md.txt):

```bash
gcloud auth application-default login --impersonate-service-account=SERVICE_ACCT_EMAIL
```


For more information about service account impersonation, see
[Use service account impersonation](https://docs.cloud.google.com/docs/authentication/use-service-account-impersonation.md.txt).

### On Google Cloud


To authenticate a workload running on Google Cloud, you use the credentials of the
service account attached to the compute resource where your code is running, such as a
[Compute Engine virtual machine (VM) instance](https://docs.cloud.google.com/compute/docs/access/create-enable-service-accounts-for-instances.md.txt#using).
This approach is the preferred authentication method for code running on a
Google Cloud compute resource.


For most services, you must attach the service account when you create the
resource that will run your code; you cannot add or replace the service account
later. Compute Engine is an exception---it lets you attach a service
account to a VM instance at any time.

Use the gcloud CLI to create a service account and attach it to your
resource:

1.
   [Install](https://docs.cloud.google.com/sdk/docs/install) the Google Cloud CLI.

   After installation,
   [initialize](https://docs.cloud.google.com/sdk/docs/initializing) the Google Cloud CLI by running the following command:

   ```bash
   gcloud init
   ```


   If you're using an external identity provider (IdP), you must first
   [sign in to the gcloud CLI with your federated identity](https://docs.cloud.google.com/iam/docs/workforce-log-in-gcloud.md.txt).
2. Set up authentication:

   1. Ensure that you have the Create Service Accounts IAM role (`roles/iam.serviceAccountCreator`) and the Project IAM Admin role (`roles/resourcemanager.projectIamAdmin`). [Learn how to grant roles](https://docs.cloud.google.com/iam/docs/granting-changing-revoking-access.md.txt).
   2.
      Create the service account:

      ```bash
      gcloud iam service-accounts create SERVICE_ACCOUNT_NAME
      ```


      Replace `SERVICE_ACCOUNT_NAME` with a name for the service account.
   3.
      To provide access to your project and your resources, grant a role to the service account:

      ```bash
      gcloud projects add-iam-policy-binding PROJECT_ID --member="serviceAccount:SERVICE_ACCOUNT_NAME@PROJECT_ID.iam.gserviceaccount.com" --role=ROLE
      ```


      Replace the following:
      - `SERVICE_ACCOUNT_NAME`: the name of the service account
      - `PROJECT_ID`: the project ID where you created the service account
      - `ROLE`: the role to grant

      > [!NOTE]
      > **Note** : The `--role` flag affects which resources the service account can access in your project. You can revoke these roles or grant additional roles later. In production environments, do not grant the Owner, Editor, or Viewer roles. Instead, grant a [predefined role](https://docs.cloud.google.com/iam/docs/understanding-roles#predefined_roles) or [custom role](https://docs.cloud.google.com/iam/docs/understanding-custom-roles) that meets your needs.

   4. To grant another role to the service account, run the command as you did in the previous step.
   5.
      Grant the required role to the principal that
      will attach the service account to other resources.

      ```bash
      gcloud iam service-accounts add-iam-policy-binding SERVICE_ACCOUNT_NAME@PROJECT_ID.iam.gserviceaccount.com --member="user:USER_EMAIL" --role=roles/iam.serviceAccountUser
      ```


      Replace the following:
      - `SERVICE_ACCOUNT_NAME`: the name of the service account
      - `PROJECT_ID`: the project ID where you created the service account
      - `USER_EMAIL`: the email address for a Google Account
3.
   Create the resource that will run your code, and attach the service account to that
   resource. For example, if you use Compute Engine:

   Create a Compute Engine instance. Configure the instance as follows:
   - Replace `INSTANCE_NAME` with your preferred instance name.
   - Set the `--zone` flag to the [zone](https://docs.cloud.google.com/compute/docs/zones#available) in which you want to create your instance.
   - Set the `--service-account` flag to the email address for the service account that you created.

   ```bash
   gcloud compute instances create INSTANCE_NAME --zone=ZONE --service-account=SERVICE_ACCOUNT_EMAIL
   ```


For more information about authenticating to Google APIs, see
[Authentication methods](https://docs.cloud.google.com/docs/authentication.md.txt).

### On-premises or on a different cloud provider


The preferred method to set up authentication from outside of Google Cloud is to use
workload identity federation. For more information, see
[Set up ADC for on-premises or another cloud provider](https://docs.cloud.google.com/docs/authentication/set-up-adc-on-premises.md.txt)
in the authentication documentation.

## Access control for Cloud Storage


After you authenticate to Cloud Storage, you must be authorized to access
Google Cloud resources. Cloud Storage uses
Identity and Access Management (IAM) for authorization.


For more information about the roles for Cloud Storage, see
[Overview of access control](https://docs.cloud.google.com/storage/docs/access-control.md.txt).
For more information about IAM and authorization, see
[IAM overview](https://docs.cloud.google.com/iam/docs/overview.md.txt).

## Authorize using service account credentials

<br />

For most development and production environments, the recommended practice is to use [Application Default Credentials (ADC)](https://docs.cloud.google.com/docs/authentication/provide-credentials-adc.md.txt). Using ADC keeps credentials out of your application code and configuration files, reducing security risks.

However, if you want to use credentials from a source other than ADC, pass a [credentials](https://github.com/googleapis/google-cloud-python/blob/7bfa41a6746c43125f3534104aaaa7e8b18758ec/packages/google-auth/google/oauth2/service_account.py#L98) object directly to the client. For example, you might retrieve service account keys from an in-memory secret vault or configuration stream. You then use these keys to initialize the client dynamically.

The following example shows how to use the Cloud Storage Python client library to authenticate with in-memory service account credentials:

```python
from google.cloud import storage
from google.oauth2 import service_account

# Replace with your in-memory service account JSON key info
service_account_info = {
    "type": "service_account",
    "project_id": "your-project-id",
    # ... other service account private key fields ...
}

# Create credentials from the in-memory dictionary
credentials = service_account.Credentials.from_service_account_info(service_account_info)

# Initialize the Storage client with the custom credentials
storage_client = storage.Client(
    project=service_account_info["project_id"],
    credentials=credentials
)

# Use the client to list buckets, for example
buckets = storage_client.list_buckets()
for bucket in buckets:
    print(bucket.name)
```

For details on other languages and security requirements when handling external credentials, see [Authenticate with client libraries](https://docs.cloud.google.com/docs/authentication/client-libraries.md.txt).

## What's next

- Learn about [browser-based downloads using cookie authentication](https://docs.cloud.google.com/storage/docs/request-endpoints.md.txt#cookieauth)
- Learn about [Cloud Storage OAuth 2.0 scopes](https://docs.cloud.google.com/storage/docs/oauth-scopes.md.txt)
- Explore [user account credential use cases](https://docs.cloud.google.com/storage/docs/user-accounts.md.txt)
- Learn about [Google Cloud authentication methods](https://docs.cloud.google.com/docs/authentication.md.txt#auth-decision-tree).
- See a list of [authentication use cases](https://docs.cloud.google.com/docs/authentication/use-cases.md.txt).