# Providers, shared locals and the AMI lookup for the reference/staging stack.
#
# Two providers: the default one in `region` (VPC, hosts, ECR, most secrets) and
# an aliased one in `backup_region` for the off-site pgBackRest bucket only
# (ADR-0032 §5). Credentials come from the operator's environment / profile —
# nothing is written here (ADR-0034).

provider "aws" {
  region = var.region
  default_tags {
    tags = local.common_tags
  }
}

provider "aws" {
  alias  = "backup"
  region = var.backup_region
  default_tags {
    tags = local.common_tags
  }
}

locals {
  name = "${var.project}-${var.environment}"

  common_tags = merge(
    {
      Project     = var.project
      Environment = var.environment
      ManagedBy   = "terraform"
      Component   = "reference-env"
    },
    var.tags,
  )
}

# Fail early, with a clear message, if the off-site rule is violated.
resource "terraform_data" "preconditions" {
  lifecycle {
    precondition {
      condition     = var.backup_region != var.region
      error_message = "backup_region (${var.backup_region}) must differ from region (${var.region}): the backup repository has to be off-site (ADR-0032 §5)."
    }
    precondition {
      condition     = var.operator_cidr != "0.0.0.0/0" || var.environment == "staging"
      error_message = "operator_cidr is 0.0.0.0/0 on a non-staging environment; lock it to your own address."
    }
  }
}

# Latest Debian 13 (trixie) AMI, to match the service's debian:trixie-slim
# runtime (Dockerfile) and PGDG package availability on the database host.
data "aws_ami" "debian" {
  most_recent = true
  owners      = ["136693071363"] # Debian

  filter {
    name   = "name"
    values = ["debian-13-amd64-*"]
  }
  filter {
    name   = "virtualization-type"
    values = ["hvm"]
  }
  filter {
    name   = "root-device-type"
    values = ["ebs"]
  }
}

data "aws_availability_zones" "available" {
  state = "available"
}

# The account id gives the backup bucket a deterministic, globally-unique suffix
# (bucket names are global), so no random state is needed.
data "aws_caller_identity" "current" {}
