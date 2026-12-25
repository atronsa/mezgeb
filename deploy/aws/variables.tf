# Inputs for the reference/staging stack. Copy terraform.tfvars.example to
# terraform.tfvars and fill in at least `operator_cidr` and `key_name`.

variable "project" {
  description = "Name prefix and tag applied to every resource."
  type        = string
  default     = "mezgeb"
}

variable "environment" {
  description = "Environment name (staging | reference | prod). Tags and resource names carry it so one AWS account can hold more than one."
  type        = string
  default     = "staging"

  validation {
    condition     = contains(["staging", "reference", "prod"], var.environment)
    error_message = "environment must be one of: staging, reference, prod."
  }
}

variable "region" {
  description = "Primary region: where the VPC, the database and the app host live. Default matches deploy/backup/pgbackrest.conf's placeholder."
  type        = string
  default     = "eu-west-1"
}

variable "backup_region" {
  description = "Off-site region for the pgBackRest repository bucket. MUST differ from `region` so one site's loss does not take the backups with it (ADR-0032 §5)."
  type        = string
  default     = "eu-central-1"

  # Note: a hard equality check against region cannot be expressed in a
  # variable validation (it may not reference another variable). main.tf
  # enforces backup_region != region with a precondition.
}

variable "operator_cidr" {
  description = "CIDR allowed to reach SSH (22), the public API port (8080) and the monitoring ports. Set this to your own address (e.g. \"203.0.113.4/32\"); never leave it as 0.0.0.0/0 for anything but a throwaway."
  type        = string
}

variable "key_name" {
  description = "Name of an EXISTING EC2 key pair in `region`, for SSH to both hosts. Create it out of band (aws ec2 create-key-pair) and keep the private key off this repo."
  type        = string
}

variable "db_instance_type" {
  description = "Database host size. Pin it and keep it fixed across perf runs (ADR-0024: absolute numbers only mean something on fixed reference hardware)."
  type        = string
  default     = "m6i.xlarge"
}

variable "app_instance_type" {
  description = "App/proxy host size (also runs Prometheus + Grafana when enable_monitoring is true)."
  type        = string
  default     = "m6i.large"
}

variable "db_data_volume_gb" {
  description = "Size of the dedicated gp3 data volume mounted at the PostgreSQL data directory on the database host."
  type        = number
  default     = 100
}

variable "enable_monitoring" {
  description = "Open the Prometheus (9090) and Grafana (3000) ports on the app host to operator_cidr. The monitoring stack itself is brought up from deploy/monitoring by the app host's cloud-init."
  type        = bool
  default     = true
}

variable "offline_payments" {
  description = "Whether this environment runs offline payments (provisions a second Secrets Manager entry for the P-256 offline-issuer key). Leave false unless offline is enabled here."
  type        = bool
  default     = false
}

variable "vpc_cidr" {
  description = "CIDR for the environment VPC."
  type        = string
  default     = "10.20.0.0/16"
}

variable "budget_alert_emails" {
  description = "Email addresses to notify when the cost budget is tripped. Leave empty (default) and NO budget is created. AWS emails each address a confirmation once."
  type        = list(string)
  default     = []
}

variable "budget_monthly_limit" {
  description = "Monthly budget limit in USD. The 80 percent (actual) and 100 percent (forecast) alarms are relative to this."
  type        = number
  default     = 50
}

variable "budget_early_alert_amount" {
  description = "Absolute USD figure for the early ACTUAL alarm, so any spend before the Activate credits land is caught at once."
  type        = number
  default     = 2
}

variable "tags" {
  description = "Extra tags merged onto every resource."
  type        = map(string)
  default     = {}
}
