# Terraform and provider version pins for the mezgeb reference/staging stack.
# Pinned so a plan is reproducible; the stack is applied with the operator's own
# AWS credentials (never baked in — see README.md and ADR-0033 §1, ADR-0034).

terraform {
  required_version = ">= 1.6.0"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 5.60"
    }
  }

  # State is local by default. For a shared environment, point this at an S3
  # backend (with DynamoDB locking) created out of band; left commented so a
  # first `terraform init` works with no pre-existing bucket.
  #
  # backend "s3" {
  #   bucket         = "mezgeb-tfstate"
  #   key            = "reference-env/terraform.tfstate"
  #   region         = "eu-west-1"
  #   dynamodb_table = "mezgeb-tflock"
  #   encrypt        = true
  # }
}
