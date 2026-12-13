locals {
  prefix  = "postgres/"
  bucket  = aws_s3_bucket.vault.arn
  objects = "${local.bucket}/${local.prefix}*"
}

resource "aws_s3_bucket_policy" "vault" {
  bucket = aws_s3_bucket_public_access_block.vault.bucket
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "RequireTLS"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:*"
        Resource  = [local.bucket, "${local.bucket}/*"]
        Condition = { Bool = { "aws:SecureTransport" = "false" } }
      },
      {
        Sid       = "RequireNewKey"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:PutObject"
        Resource  = local.objects
        # Uploading parts cannot carry this header. Completing the upload must.
        Condition = {
          BoolIfExists    = { "s3:ObjectCreationOperation" = "true" }
          StringNotEquals = { "s3:if-none-match" = "*" }
        }
      },
      {
        Sid       = "RejectAlternateEncryption"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:PutObject"
        Resource  = local.objects
        Condition = {
          Null            = { "s3:x-amz-server-side-encryption" = "false" }
          StringNotEquals = { "s3:x-amz-server-side-encryption" = "AES256" }
        }
      }
    ]
  })
}

# Keep policy attachment separate from provisioning so the vault creates no credentials.
resource "aws_iam_policy" "writer" {
  name_prefix = "railway-backup-write-"
  policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = ["s3:PutObject"], Resource = local.objects }]
  })
}

resource "aws_iam_policy" "restore" {
  name_prefix = "railway-backup-restore-"
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect    = "Allow"
        Action    = ["s3:ListBucket", "s3:ListBucketVersions"]
        Resource  = local.bucket
        Condition = { StringLike = { "s3:prefix" = "${local.prefix}*" } }
      },
      {
        Effect   = "Allow"
        Action   = ["s3:GetObject", "s3:GetObjectVersion"]
        Resource = local.objects
      }
    ]
  })
}

output "writer_policy_arn" {
  value = aws_iam_policy.writer.arn
}

output "restore_policy_arn" {
  value = aws_iam_policy.restore.arn
}
