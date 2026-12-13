variable "account_id" {
  description = "Only allow this AWS account when planning a real deployment."
  type        = string
  validation {
    condition     = can(regex("^[0-9]{12}$", var.account_id))
    error_message = "Specify the 12-digit recovery account ID."
  }
}

variable "region" {
  description = "AWS region selected for the recovery bucket."
  type        = string
  nullable    = false
}

variable "retention_days" {
  description = "Age at which a current backup object becomes eligible for expiration."
  type        = number
  default     = 30
  validation {
    condition     = var.retention_days >= 7 && var.retention_days <= 365 && floor(var.retention_days) == var.retention_days
    error_message = "Choose a whole number of days from 7 to 365."
  }
}

resource "aws_s3_bucket" "vault" {
  bucket_prefix = "railway-pg-"
  force_destroy = false
  tags          = { Project = "railway", Purpose = "postgres-recovery" }
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_s3_bucket_public_access_block" "vault" {
  bucket                  = aws_s3_bucket.vault.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "vault" {
  bucket = aws_s3_bucket.vault.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "vault" {
  bucket = aws_s3_bucket.vault.id
  rule {
    blocked_encryption_types = ["SSE-C"]
    apply_server_side_encryption_by_default {
      sse_algorithm = "AES256"
    }
  }
}

resource "aws_s3_bucket_versioning" "vault" {
  bucket = aws_s3_bucket.vault.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "vault" {
  bucket = aws_s3_bucket_versioning.vault.bucket
  rule {
    id     = "postgres-recovery-window"
    status = "Enabled"
    filter {
      prefix = local.prefix
    }
    expiration {
      days = var.retention_days
    }
    noncurrent_version_expiration {
      noncurrent_days = 7
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 1
    }
  }
}

output "backup_uri" {
  value = "s3://${aws_s3_bucket.vault.id}/${local.prefix}"
}
