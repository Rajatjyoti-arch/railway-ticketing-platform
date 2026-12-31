terraform {
  # Write-only arguments keep the database password out of Terraform state.
  required_version = ">= 1.11, < 2.0"
  required_providers {
    aws    = { source = "hashicorp/aws", version = "~> 6.75" }
    random = { source = "hashicorp/random", version = "~> 3.7" }
  }
  # railpass.sh names the bucket and lets one run at a time work. It uses no lock file, because
  # a closed CloudShell would leave one behind. Set use_lockfile before a second person deploys.
  backend "s3" {
    key     = "terraform.tfstate"
    region  = "ap-south-1"
    encrypt = true
  }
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
