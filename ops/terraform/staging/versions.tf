terraform {
  # Write-only arguments keep the database password out of Terraform state.
  required_version = ">= 1.11, < 2.0"
  required_providers {
    aws    = { source = "hashicorp/aws", version = "~> 6.75" }
    random = { source = "hashicorp/random", version = "~> 3.7" }
  }
  # Add a remote backend with locking before more than one person deploys.
}

provider "aws" {
  region              = "ap-south-1"
  allowed_account_ids = [var.account_id]
  default_tags { tags = local.tags }
}

locals {
  name = "railpass-staging"
  tags = { Project = "railpass", Environment = "staging" }
  port = 8080
}
