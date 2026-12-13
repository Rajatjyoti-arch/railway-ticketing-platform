# PostgreSQL recovery vault on AWS

This Terraform root defines one S3 bucket and two unattached IAM policies. It prepares storage for physical base backups, WAL and manifests under `postgres/`. The application receives no AWS credentials. Upload scheduling, database hosting, cross-region replication and live restore drills remain deployment work.

## Verify without an AWS account

```sh
cd ops/terraform
terraform fmt -check
terraform init -backend=false -input=false -lockfile=readonly
terraform validate
terraform test
```

Initialization downloads the signed AWS provider. The four tests run [mocked plans](https://developer.hashicorp.com/terraform/language/tests/mocking). They check policy structure, default retention, account ID validation and the minimum retention window. They do not exercise IAM authorization or upload any data. Local verification used Terraform 1.17.3 and AWS provider 6.75.0.

## Deployment contract

- For a reviewed deployment, supply `account_id` and `region` explicitly. The AWS provider restricts changes to the declared recovery account. Use protected remote state with locking and short-lived operator credentials. Review the actual plan and spending limits before provisioning.
- The bucket blocks public access and ACLs, denies non-TLS traffic, enables versioning and uses [S3-managed encryption](https://docs.aws.amazon.com/AmazonS3/latest/userguide/UsingServerSideEncryption.html). Customer-provided keys and alternate encryption overrides are blocked. Keep secrets and passenger data out of object keys and metadata.
- Attach `writer_policy_arn` only to the dedicated uploader role and `restore_policy_arn` only to a separate recovery role in that account. Check for additional grants on each role. The writer can only put objects under the backup prefix. The reader can list that prefix and retrieve current and historical versions. Neither policy grants delete access.
- Use immutable keys such as `postgres/<cluster-id>/<timeline>/wal/<segment>` and unique IDs for base backups. Sign requests with SigV4. Send `If-None-Match: *` on PutObject and CompleteMultipartUpload. [Conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes-enforce.html) prevent replacement of a current object. A collision needs independent checksum verification before accepting a retry as successful. The uploader has no read access. Supply an external trusted manifest for restore verification.
- This is append-only access for a restricted writer. [Versioned key checks](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html) permit reuse after expiration, and privileged operators can change policy. Terraform's `prevent_destroy` protects against a planned bucket replacement while configured. Regulatory immutability requires a separate retention decision and controls.

## Retention and costs

`retention_days` defaults to 30 and accepts whole days from 7 to 365. [Lifecycle expiration](https://docs.aws.amazon.com/AmazonS3/latest/userguide/lifecycle-expire-general-considerations.html) places a delete marker over a current object. Old versions become eligible for permanent deletion after another seven days. Incomplete multipart uploads expire after one day. Keep each required base backup and continuous WAL chain inside the current window, allowing time for late uploads and a full restore. Alert on failed backups and WAL gaps.

For a daily full backup, estimate storage as `(compressed backup GiB + daily WAL GiB) × (retention_days + 7)`, then add multipart overhead, requests and restore transfer using [regional pricing](https://aws.amazon.com/s3/pricing/). This is an estimate. No budget cap or free-tier assumption is built in.

## Hosted acceptance

1. Verify the writer can create a synthetic object at `backup_uri` and cannot overwrite it, omit the precondition, read it or delete a version. Verify the restore role cannot write. Test multipart completion too.
2. From an isolated recovery host, retrieve a full backup and every required WAL segment by version. Check an independent manifest, run `pg_verifybackup`, and restore to a recorded transaction boundary.
3. Reconcile client receipts and charges. Repeat the [writer recovery checks](../../docs/RECOVERY.md) using the deployment's real fencing and routing mechanism. Record lost acknowledgements and time to a verified fresh booking with the source host offline.
