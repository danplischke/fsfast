> Source: <https://developers.google.com/workspace/drive/api/guides/limits> (retrieved 2026-12-17). Copyright Google LLC. Licensed under the Creative Commons Attribution 4.0 License (https://creativecommons.org/licenses/by/4.0/); code samples under Apache-2.0. Converted from HTML to Markdown with pandoc; site navigation removed, otherwise unmodified.

# Drive API and MCP server quotas  \|  Google Drive  \|  Google for Developers

<div class="devsite-article-body clearfix">

As of May 1, 2026, the Gmail API, Google Calendar API, and Google Drive API have updated usage quotas. All eight generally available Google Workspace MCP servers follow Standard Tier and Scaled Tier quota rules, including a Standard Tier limit of 5,000 requests per day, per project, per product. Standard Tier limits and Scaled Tier billing take effect across all projects on April 1, 2027. Per-request billing applies initially to the Gmail API, Calendar API, and Drive API and their MCP servers. For rollout timelines and policy details, see [Usage tiers and quotas for Google Workspace APIs and MCP servers](/workspace/guides/quota-usage-tiers).

As the Google Drive API is a shared service, we apply quotas to make sure it's used fairly by all users and to protect the overall performance of the Google Workspace system.

Use this document to understand Drive API and MCP server usage and quotas. For pricing, see [Understand Google Workspace API and MCP server pricing and billing tiers](/workspace/guides/quota-pricing).

## Monitor your usage

There are two ways to monitor your Drive API and MCP server usage and quota information:

1.  To monitor your usage from the Quotas & System Limits tab of an API or MCP service page:

    - **Drive API**: In the Google Cloud console, click **Menu** <span class="material-icons" aria-hidden="true" translate="no">menu</span> <span aria-label="and then">\></span> **APIs & Services** <span aria-label="and then">\></span> **Enabled APIs & Services** <span aria-label="and then">\></span> **Google Drive API** <span aria-label="and then">\></span> **Quotas & System Limits**.

      <a href="https://console.cloud.google.com/apis/api/drive.googleapis.com/quotas" class="button button-blue" data-track-type="tasks" data-track-name="consoleLink" data-track-metadata-end-goal="openApiQuotas" target="console">Go to Drive API Quotas &amp; System Limits</a>

    - **Google Drive MCP server**: In the Google Cloud console, click **Menu** <span class="material-icons" aria-hidden="true" translate="no">menu</span> <span aria-label="and then">\></span> **APIs & Services** <span aria-label="and then">\></span> **Enabled APIs & Services** <span aria-label="and then">\></span> **Drive MCP API** <span aria-label="and then">\></span> **Quotas & System Limits**.

      <a href="https://console.cloud.google.com/apis/api/drivemcp.googleapis.com/quotas" class="button button-blue" data-track-type="tasks" data-track-name="consoleLink" data-track-metadata-end-goal="openMcpQuotas" target="console">Go to Drive MCP API Quotas &amp; System Limits</a>

2.  To monitor your usage from the Google Workspace dashboard:

    1.  In the Google Cloud console, click **Menu** <span class="material-icons" aria-hidden="true" translate="no">menu</span> <span aria-label="and then">\></span> the **View all products** tile <span aria-label="and then">\></span> **Google Workspace** <span aria-label="and then">\></span> **Dashboard**.

        <a href="https://console.cloud.google.com/workspace-api/dashboard" class="button button-blue" data-track-type="tasks" data-track-name="consoleLink" data-track-metadata-end-goal="openWorkspaceApiDashboard" target="console">Go to Google Workspace dashboard</a>

    2.  If prompted to select a Google Cloud project, select the one that you want to monitor.

    3.  Optionally, in the upper-right corner of the Dashboard tab, you can set the time range (1 day, 7 days, or 30 days). This lets you gauge your usage over different periods.

    **Note:** The Google Workspace dashboard doesn't display the Drive MCP server's Standard Tier limit of 5,000 requests per day, per project. To monitor that limit, view the **Quotas & System Limits** tab on the **Drive MCP API** page.

<span id="increase"></span>

## Usage tiers

Google Workspace APIs are accessible under two tiers:

- **Standard Tier**: Enabled by default at no cost for all new and existing Cloud projects, with published usage limits. Starting November 24, 2026, projects with higher limits keep running, but they can't request additional quota without enrolling in the Scaled Tier (or attesting to the internal-use exception). Starting April 1, 2027, unenrolled projects revert to Standard Tier limits, and excess requests are throttled. Usage on this tier never produces charges on a Google Cloud bill.
  - **Standard Tier with internal-use exception**: Designate eligible internal projects as "Internal-use exception" and request higher per-project REST API and MCP server usage quotas without switching to the Scaled Tier. Internal agentic use cases aren't required to use MCP and can choose to use REST APIs, MCP servers, or the [Google Workspace command-line interface](/workspace/guides/workspace-cli), `gwscli`.
- **Scaled Tier**: Designed for applications and AI agents that need higher rate quotas. Starting April 1, 2027, Drive API charges apply after daily usage exceeds the bucket's [daily no-charge allowance](#daily-threshold) for the linked Google Cloud Billing account. On the same date, Scaled Tier Drive MCP server usage begins incurring charges from the first request (with no daily no-charge allowance). Prices are quoted across four [billing tier buckets](/workspace/guides/quota-pricing#billing-buckets) (Light, Medium, Plus, and Premium).

**Note:** MCP requirement enforcement starts February 1, 2027. External AI agents or similar access tools calling Google Workspace data must use Google Workspace MCP servers or `gwscli`. Internal agentic use cases aren't required to use MCP and can choose to use REST APIs, MCP servers, or `gwscli`.

To learn more about tier policies, quotas, and pricing, see [Usage tiers and quotas for Google Workspace APIs and MCP servers](/workspace/guides/quota-usage-tiers).

<span id="billing-threshold"></span>

## Daily no-charge allowances

Projects on the Standard Tier never incur Google Cloud charges (GA MCP servers are capped at 5,000 no-cost requests per day, per project). For Cloud projects enrolled in the Scaled Tier, the following billing rules apply:

- **Drive API**: Your linked Google Cloud Billing account receives daily no-charge allowances of HTTP `2xx` (`200`–`299`) requests—including `200 OK` and `204 No Content` responses—for each [billing tier bucket](/workspace/guides/quota-pricing#daily-allowances) (20,000,000 Light, 7,000,000 Medium, 4,000,000 Plus, and 1,000,000 Premium requests per day across all projects sharing the billing account), resetting at midnight Pacific Time (PT). Both Google Cloud Billing and the Google Cloud console count only HTTP `2xx` responses, excluding `3xx`, `4xx`, and `5xx` responses.
- **Drive MCP server**: Scaled Tier MCP usage has no daily no-charge allowance (0 billing units per day), so charges apply from the first successful HTTP `2xx` request starting April 1, 2027. Failed `tools/call` requests that return HTTP `200` with `isError: true` in the JSON-RPC response don't count toward Scaled Tier billing. This exclusion covers tool execution and argument-translation errors such as invalid arguments, missing resources, permission denials, and declined user confirmations. HTTP `3xx`, `4xx`, and `5xx` responses also don't count toward billing.

Non-billed responses, such as `304 Not Modified` and `4xx` or `5xx` error responses, still count toward 1-minute rate-limit quotas. Failed MCP `tools/call` requests also count toward 1-minute rate-limit quotas and the Standard Tier daily MCP limit of 5,000 requests per day, per project.

<span id="quotas"></span>

## Drive API quotas

Quotas are defined in terms of [quota units](#per-method-quota), an abstract unit of measurement representing Drive resource usage.

The Drive API defines three types of quotas:

- **Per minute per project:** The maximum number of quota units your Cloud project can use in one minute.

- **Per minute per user per project:** The maximum number of quota units that any single user can make within your Cloud project in one minute. This quota helps ensure a fair distribution of capacity among your app's users.

- **Per day per project:** The maximum number of bytes your Cloud project can egress within a 24-hour period. Daily quotas reset at midnight Pacific Time (PT). The Drive API doesn't enforce this quota yet; once enforcement begins, the 1 TiB daily limit applies.

The following table details these usage limits:

| Usage limit type                | Limit                   |
|---------------------------------|-------------------------|
| Per minute per project          | 1,000,000 quota units   |
| Per minute per user per project | 325,000 quota units     |
| Per day per project             | 1 TiB, not yet enforced |

If you exceed a quota, you'll receive a [`403: User rate limit exceeded`](/workspace/drive/api/guides/handle-errors#user-rate-limit) HTTP status code response. Additional rate limit checks on the Drive backend might also generate a [`429: Rate limit exceeded`](/workspace/drive/api/guides/handle-errors#rate-limit-exceeded) response. If this happens, you should use an [exponential backoff algorithm](#exponential-backoff) and try again later.

## Per-method quota unit costs

The number of quota units consumed per request varies depending on the method called.

A [billing tier bucket](/workspace/guides/quota-pricing#billing-buckets) is a pricing category (Light, Medium, Plus, or Premium) that groups API methods and MCP operations based on their resource intensity, operational complexity, and payload size. Under the Scaled Tier, REST API operations within a bucket only begin counting as billable requests after daily traffic exceeds that specific bucket's independent daily no-charge allowance.

The following tables outline the per-method quota unit usage and associated billing tier bucket:

### Read methods

- **Quota units:** 5
- **Billing tier bucket:** Light

| Method                                    |
|-------------------------------------------|
| `drive.about.get`                         |
| `drive.accessproposals.get`               |
| `drive.approvals.get`                     |
| `drive.apps.get`                          |
| `drive.changes.get`                       |
| `drive.children.get`                      |
| `drive.comments.get`                      |
| `drive.drives.get`                        |
| `drive.files.get` without `alt=media`     |
| `drive.parents.get`                       |
| `drive.permissions.get`                   |
| `drive.properties.get`                    |
| `drive.replies.get`                       |
| `drive.revisions.get` without `alt=media` |
| `drive.teamdrives.get`                    |

### List methods

- **Quota units:** 100
- **Billing tier bucket:** Plus

| Method                                      |
|---------------------------------------------|
| `drive.accessproposals.list`                |
| `drive.apps.list`                           |
| `drive.changes.list`, `drive.changes.watch` |
| `drive.children.list`                       |
| `drive.comments.list`                       |
| `drive.drives.list`                         |
| `drive.files.list`, `drive.files.watch`     |
| `drive.parents.list`                        |
| `drive.permissions.list`                    |
| `drive.properties.list`                     |
| `drive.replies.list`                        |
| `drive.revisions.list`                      |
| `drive.teamdrives.list`                     |

### Edit methods

- **Quota units:** 50
- **Billing tier bucket:** Medium

| Method                                                                                                                                                                                                                                                 |
|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `drive.approvals.decline`                                                                                                                                                                                                                              |
| `drive.children.delete`, `drive.children.insert`                                                                                                                                                                                                       |
| `drive.comments.create`, `drive.comments.delete`, `drive.comments.insert`, `drive.comments.patch`, `drive.comments.update`                                                                                                                             |
| `drive.drives.create`, `drive.drives.delete`, `drive.drives.hide`, `drive.drives.insert`, `drive.drives.unhide`, `drive.drives.update`                                                                                                                 |
| `drive.files.copy`, `drive.files.create`, `drive.files.delete`, `drive.files.emptyTrash`, `drive.files.insert`, `drive.files.modifyLabels`, `drive.files.patch`, `drive.files.touch`, `drive.files.trash`, `drive.files.untrash`, `drive.files.update` |
| `drive.parents.delete`, `drive.parents.insert`                                                                                                                                                                                                         |
| `drive.permissions.create`, `drive.permissions.delete`, `drive.permissions.insert`, `drive.permissions.patch`, `drive.permissions.update`                                                                                                              |
| `drive.properties.delete`, `drive.properties.insert`, `drive.properties.patch`, `drive.properties.update`                                                                                                                                              |
| `drive.replies.create`, `drive.replies.delete`, `drive.replies.insert`, `drive.replies.patch`, `drive.replies.update`                                                                                                                                  |
| `drive.revisions.delete`, `drive.revisions.patch`, `drive.revisions.update`                                                                                                                                                                            |
| `drive.teamdrives.create`, `drive.teamdrives.delete`, `drive.teamdrives.insert`, `drive.teamdrives.update`                                                                                                                                             |

### Download methods

- **Quota units:** 200

| Method                                       | Billing tier bucket |
|----------------------------------------------|---------------------|
| `drive.files.download`, `drive.files.export` | Premium             |
| `drive.files.get` with `alt=media`           | Light               |
| `drive.revisions.get` with `alt=media`       | Light               |

### Other methods

- **Quota units:** 5

| Method                            | Billing tier bucket |
|-----------------------------------|---------------------|
| `drive.changes.getStartPageToken` | Light               |
| `drive.channels.stop`             | Medium              |
| `drive.files.generateCseToken`    | Light               |
| `drive.files.generateIds`         | Light               |
| `drive.files.listLabels`          | Light               |
| `drive.operations.get`            | Not billed          |
| `drive.permissions.getIdForEmail` | Light               |

## Upload and storage limits

The following limits are enforced when working with the Drive API:

- Google Workspace users can only upload 750 GB per day between My Drive and all shared drives. This limit also applies to copies.

- Users who reach the 750 GB limit or upload a file larger than 750 GB can't upload or copy additional files until 24 hours have passed.

- The maximum file size that users can upload is 5 TB. Only the first file that breaks the limit completes uploading. The maximum file size that users can copy is 750 GB.

- [Notifications](/workspace/drive/api/guides/push) delivered to the address specified when opening a notification channel don't count against your quota limits. However, calls to the [`changes.watch`](/workspace/drive/api/reference/rest/v3/changes/watch), [`channels.stop`](/workspace/drive/api/reference/rest/v3/channels/stop), and [`files.watch`](/workspace/drive/api/reference/rest/v3/files/watch) methods do count against your quota.

- Provided you stay within the per-minute quotas, there's no limit to the number of requests you can make per day.

- Depending on your Google Workspace edition or subscription, there are additional [Drive storage limits](https://knowledge.workspace.google.com/admin/drive/storage-and-upload-limits-for-google-workspace).

- For more information, see [File and folder limits](/workspace/drive/api/guides/folder#folder-limits) and [File and folder limits in shared drives](/workspace/drive/api/guides/manage-shareddrives#folder-limits).

## Drive MCP server quotas

The Drive MCP server uses categorized request count metrics for per-minute quotas and a request count metric for daily quotas. The following tables detail these quotas, along with the quota category and billing tier bucket for each Drive MCP server tool.

The Drive MCP server enforces three types of quotas:

- **Per minute per project:** The maximum number of requests in each category that your Cloud project can make in one minute.

- **Per minute per user per project:** The maximum number of requests in each category that any single user can make within your Cloud project in one minute.

- **Per day per project (Standard Tier):** The maximum number of requests your Cloud project can make in one day on the Standard Tier, resetting at midnight Pacific Time (PT). Each tool call counts as 1 request. Requesting a higher limit requires turning on the internal-use exception for eligible internal projects or enrolling in the [Scaled Tier](#usage-tiers).

The following table details these quotas:

| Usage limit type                         | Category                                    | Limit           |
|------------------------------------------|---------------------------------------------|-----------------|
| Per minute per project                   | Point read requests (`point_read_requests`) | 10,000 requests |
|                                          | List read requests (`list_read_requests`)   | 10,000 requests |
|                                          | Write requests (`write_requests`)           | 4,000 requests  |
|                                          | Download requests (`download_requests`)     | 4,000 requests  |
| Per minute per user per project          | Point read requests (`point_read_requests`) | 3,000 requests  |
|                                          | List read requests (`list_read_requests`)   | 3,000 requests  |
|                                          | Write requests (`write_requests`)           | 1,000 requests  |
|                                          | Download requests (`download_requests`)     | 1,000 requests  |
| Per day per project on the Standard Tier | All requests                                | 5,000 requests  |

### Drive MCP toolset quotas

The following table details the query cost, daily request cost in billing units, and [billing tier bucket](/workspace/guides/quota-pricing#billing-buckets) for each `drivemcp.googleapis.com` tool on `/mcp/v1` and `/mcp/v1self`. Each tool call counts as 1 request in its per-minute quota category, 1 request toward the Standard Tier daily limit, and 1 billing unit toward Scaled Tier billing.

Combined usage across `/mcp/v1` and the [`/mcp/v1self`](/workspace/guides/mcp-elicitation#endpoints) fallback endpoint counts toward the same per-project and per-user quotas:

| Endpoint    | Tool                        | Query cost                                   | Daily request cost (billing units) | Billing tier bucket |
|-------------|-----------------------------|----------------------------------------------|------------------------------------|---------------------|
| /mcp/v1     | `add_comment_reply`         | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `copy_file`                 | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `create_file`               | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `download_file_content`     | 1 download request (`download_requests`)     | 1                                  | Premium             |
|             | `get_file_metadata`         | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `get_file_permissions`      | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `get_shared_drive_metadata` | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `list_file_revisions`       | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `list_recent_files`         | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `list_shared_drives`        | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `read_file_content`         | 1 download request (`download_requests`)     | 1                                  | Premium             |
|             | `request_access`            | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `resolve_comment_thread`    | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `search_files`              | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `share_file`                | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `trash_file`                | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `update_file`               | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `upload_file_revision`      | 1 write request (`write_requests`)           | 1                                  | Medium              |
| /mcp/v1self | `copy_file`                 | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `create_file`               | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `download_file_content`     | 1 download request (`download_requests`)     | 1                                  | Premium             |
|             | `get_file_metadata`         | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `get_file_permissions`      | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `get_shared_drive_metadata` | 1 point read request (`point_read_requests`) | 1                                  | Light               |
|             | `list_file_revisions`       | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `list_recent_files`         | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `read_file_content`         | 1 download request (`download_requests`)     | 1                                  | Premium             |
|             | `search_files`              | 1 list read request (`list_read_requests`)   | 1                                  | Plus                |
|             | `trash_file`                | 1 write request (`write_requests`)           | 1                                  | Medium              |
|             | `update_file`               | 1 write request (`write_requests`)           | 1                                  | Medium              |

For more information, see the [Drive MCP Reference](/workspace/drive/api/reference/mcp).

<span id="exponential"></span>

## Troubleshoot issues

If you encounter issues with API and MCP server quotas, use the following troubleshooting options.

### Resolve time-based quota errors

For all time-based errors (maximum of N requests per X minutes), we recommend your code catches the exception and uses a *truncated exponential backoff* to make sure your devices don't generate excessive load.

Exponential backoff is a standard error handling strategy for network applications. An exponential backoff algorithm retries requests using exponentially increasing wait times between requests, up to a maximum backoff time. If requests are still unsuccessful, it's important that the delays between requests increase over time until the request is successful.

#### Example algorithm

An exponential backoff algorithm retries requests exponentially, increasing the wait time between retries up to a maximum backoff time. For example:

1.  Make a request to the Google Drive API.
2.  If the request fails, wait 1 second + `random_number_milliseconds` and retry the request.
3.  If the request fails, wait 2 seconds + `random_number_milliseconds` and retry the request.
4.  If the request fails, wait 4 seconds + `random_number_milliseconds` and retry the request.
5.  Do so up to a `maximum_backoff` time.
6.  Continue waiting and retrying up to some maximum number of retries, but don't increase the wait period between retries.

where:

- The wait time is `min(((2^n)+random_number_milliseconds), maximum_backoff)`, with `n` incremented by 1 for each iteration (request).
- `random_number_milliseconds` is a random number of milliseconds less than or equal to 1,000. This helps to avoid cases in which many clients are synchronized by some situation and all retry at once, sending requests in synchronized waves. The value of `random_number_milliseconds` is recalculated after each retry request.
- `maximum_backoff` is typically 32 or 64 seconds. The appropriate value depends on the use case.

The client can continue retrying after it has reached the `maximum_backoff` time. Retries after this point don't need to continue increasing backoff time. For example, if a client uses a `maximum_backoff` time of 64 seconds, then after reaching this value, the client can retry every 64 seconds. At some point, clients should be prevented from retrying indefinitely.

The wait time between retries and the number of retries depend on your use case and network conditions.

### Resolve MCP server quota errors

When you exceed a per-minute MCP server quota, the server returns an HTTP `429 Too Many Requests` error. Use [truncated exponential backoff](#exponential-backoff) to retry HTTP `429` per-minute rate-limit errors. If you reach the Standard Tier daily limit of 5,000 requests per day, per project, wait until the quota resets at midnight Pacific Time, turn on the [internal-use exception](/workspace/guides/quota-dashboard#turn-on-internal) for eligible internal projects, or enroll in the [Scaled Tier](/workspace/guides/quota-dashboard#turn-on-scaled) and request a quota increase.

Don't run automatic exponential backoff retries on non-rate-limit `tools/call` failures that return HTTP `200` with `isError: true`, such as invalid arguments, missing resources, permission denials, or declined user confirmations. Although these failed tool calls don't count toward Scaled Tier billing, retrying them still consumes your 1-minute rate-limit quotas and the Standard Tier daily limit.

For MCP authentication and connection troubleshooting, see the Troubleshooting section in [Configure the Google Workspace MCP servers](/workspace/guides/configure-mcp-servers#troubleshooting).

## Related topics

- [Improve performance](/workspace/drive/api/guides/performance)
- [View and manage quotas](https://docs.cloud.google.com/docs/quotas/view-manage)

</div>
