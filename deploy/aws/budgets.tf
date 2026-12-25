# Cost guardrail: a monthly AWS Budget that emails before the environment burns
# through money (or Activate credits). Set budget_alert_emails to arm it; leave
# it empty and no budget is created (the default), so the stack still plans with
# no email configured.
#
# Three alarms: a low ACTUAL trip early (so pay-as-you-go spend BEFORE credits
# cannot surprise you), the usual ACTUAL trip near the limit, and a FORECAST
# trip that fires when AWS projects the month will exceed the limit. Email
# subscribers must confirm the SNS-style subscription AWS sends once.
#
# Note: AWS Budgets is a global (us-east-1) service; the default provider region
# does not matter for it. Budget data can lag actual spend by up to ~24h, so
# treat it as a backstop, not a real-time kill switch — pair it with
# `terraform destroy` between runs (see README.md).

resource "aws_budgets_budget" "monthly" {
  count = length(var.budget_alert_emails) > 0 ? 1 : 0

  name         = "${local.name}-monthly"
  budget_type  = "COST"
  limit_amount = tostring(var.budget_monthly_limit)
  limit_unit   = "USD"
  time_unit    = "MONTHLY"

  # Account-wide (no cost filter): this account was created for mezgeb and holds
  # nothing else, so a whole-account budget is the robust choice and avoids the
  # "activate the cost-allocation tag first" gotcha. To scope it to just this
  # environment instead, activate the `Environment` cost-allocation tag in the
  # Billing console, then add:
  #   cost_filter { name = "TagKeyValue"
  #                 values = [format("user:Environment$%s", var.environment)] }

  # Early trip: catch any spend at all before the credits land.
  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = var.budget_early_alert_amount
    threshold_type             = "ABSOLUTE_VALUE"
    notification_type          = "ACTUAL"
    subscriber_email_addresses = var.budget_alert_emails
  }

  # Near the limit, on actual spend.
  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = 80
    threshold_type             = "PERCENTAGE"
    notification_type          = "ACTUAL"
    subscriber_email_addresses = var.budget_alert_emails
  }

  # Projected to blow the limit this month.
  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = 100
    threshold_type             = "PERCENTAGE"
    notification_type          = "FORECASTED"
    subscriber_email_addresses = var.budget_alert_emails
  }
}
