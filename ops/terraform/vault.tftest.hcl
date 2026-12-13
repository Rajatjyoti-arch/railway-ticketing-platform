mock_provider "aws" {
  override_during = plan
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:s3:::railway-pg-test", id = "railway-pg-test" }
  }
}

variables {
  account_id = "123456789012"
  region     = "ap-south-1"
}

run "private_versioned_storage" {
  command = plan
  assert {
    condition = (
      !aws_s3_bucket.vault.force_destroy &&
      aws_s3_bucket_public_access_block.vault.block_public_acls &&
      aws_s3_bucket_public_access_block.vault.block_public_policy &&
      aws_s3_bucket_public_access_block.vault.ignore_public_acls &&
      aws_s3_bucket_public_access_block.vault.restrict_public_buckets &&
      one(aws_s3_bucket_ownership_controls.vault.rule).object_ownership == "BucketOwnerEnforced" &&
      aws_s3_bucket_versioning.vault.versioning_configuration[0].status == "Enabled" &&
      one(aws_s3_bucket_server_side_encryption_configuration.vault.rule).apply_server_side_encryption_by_default[0].sse_algorithm == "AES256" &&
      contains(one(aws_s3_bucket_server_side_encryption_configuration.vault.rule).blocked_encryption_types, "SSE-C")
    )
    error_message = "Require a private versioned bucket with owned objects and SSE-S3."
  }
  assert {
    condition = (
      aws_s3_bucket_lifecycle_configuration.vault.rule[0].status == "Enabled" &&
      aws_s3_bucket_lifecycle_configuration.vault.rule[0].filter[0].prefix == "postgres/" &&
      aws_s3_bucket_lifecycle_configuration.vault.rule[0].expiration[0].days == 30 &&
      aws_s3_bucket_lifecycle_configuration.vault.rule[0].noncurrent_version_expiration[0].noncurrent_days == 7 &&
      aws_s3_bucket_lifecycle_configuration.vault.rule[0].abort_incomplete_multipart_upload[0].days_after_initiation == 1
    )
    error_message = "Default cleanup must cover current versions, old versions and abandoned uploads."
  }
}

run "separation_and_conditional_writes" {
  command = plan
  assert {
    condition = (
      one(jsondecode(aws_iam_policy.writer.policy).Statement).Resource == "arn:aws:s3:::railway-pg-test/postgres/*" &&
      one(one(jsondecode(aws_iam_policy.writer.policy).Statement).Action) == "s3:PutObject" &&
      length(jsondecode(aws_iam_policy.restore.policy).Statement) == 2 &&
      jsondecode(aws_iam_policy.restore.policy).Statement[0].Condition.StringLike["s3:prefix"] == "postgres/*" &&
      jsondecode(aws_iam_policy.restore.policy).Statement[1].Resource == "arn:aws:s3:::railway-pg-test/postgres/*" &&
      toset(flatten([for s in jsondecode(aws_iam_policy.restore.policy).Statement : s.Action])) ==
      toset(["s3:GetObject", "s3:GetObjectVersion", "s3:ListBucket", "s3:ListBucketVersions"])
    )
    error_message = "Writers only append under the backup prefix. Restore access is read-only."
  }
  assert {
    condition = (
      alltrue([for s in jsondecode(aws_s3_bucket_policy.vault.policy).Statement : s.Effect == "Deny" && s.Principal == "*"]) &&
      jsondecode(aws_s3_bucket_policy.vault.policy).Statement[0].Condition.Bool["aws:SecureTransport"] == "false" &&
      jsondecode(aws_s3_bucket_policy.vault.policy).Statement[1].Resource == "arn:aws:s3:::railway-pg-test/postgres/*" &&
      jsondecode(aws_s3_bucket_policy.vault.policy).Statement[1].Condition.StringNotEquals["s3:if-none-match"] == "*" &&
      jsondecode(aws_s3_bucket_policy.vault.policy).Statement[1].Condition.BoolIfExists["s3:ObjectCreationOperation"] == "true" &&
      jsondecode(aws_s3_bucket_policy.vault.policy).Statement[2].Condition.StringNotEquals["s3:x-amz-server-side-encryption"] == "AES256"
    )
    error_message = "Writes must use TLS, create fresh keys and preserve the vault's encryption policy."
  }
}

run "reject_short_retention" {
  command = plan
  variables {
    retention_days = 1
  }
  expect_failures = [var.retention_days]
}

run "reject_bad_account" {
  command = plan
  variables {
    account_id = "unknown"
  }
  expect_failures = [var.account_id]
}
