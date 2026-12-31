# Create this before anything that costs money, as docs/AWS_DEPLOYMENT.md explains.
resource "aws_budgets_budget" "monthly" {
  name         = local.name
  budget_type  = "COST"
  limit_amount = tostring(var.monthly_budget_usd)
  limit_unit   = "USD"
  time_unit    = "MONTHLY"
  # Count what the site costs before credits. Otherwise a free account sees 0 until its credits are gone.
  cost_types {
    include_credit = false
    include_refund = false
  }
  dynamic "notification" {
    for_each = { half = [50, "ACTUAL"], most = [80, "ACTUAL"], all = [100, "ACTUAL"], forecast = [100, "FORECASTED"] }
    content {
      comparison_operator        = "GREATER_THAN"
      threshold                  = notification.value[0]
      threshold_type             = "PERCENTAGE"
      notification_type          = notification.value[1]
      subscriber_email_addresses = [var.alert_email]
    }
  }
}

resource "aws_sns_topic" "alerts" { name = "${local.name}-alerts" }

resource "aws_sns_topic_subscription" "email" {
  topic_arn = aws_sns_topic.alerts.arn
  protocol  = "email"
  endpoint  = var.alert_email
}

locals {
  balancer = { LoadBalancer = aws_lb.app.arn_suffix }
  database = { DBInstanceIdentifier = aws_db_instance.main.identifier }
  alarms = {
    errors    = ["AWS/ApplicationELB", "HTTPCode_Target_5XX_Count", "Sum", "GreaterThanThreshold", 10, local.balancer]
    unhealthy = ["AWS/ApplicationELB", "UnHealthyHostCount", "Maximum", "GreaterThanThreshold", 0, merge(local.balancer, { TargetGroup = aws_lb_target_group.app.arn_suffix })]
    missing   = ["AWS/ApplicationELB", "HealthyHostCount", "Minimum", "LessThanThreshold", var.app_copies, merge(local.balancer, { TargetGroup = aws_lb_target_group.app.arn_suffix })]
    disk      = ["AWS/RDS", "FreeStorageSpace", "Minimum", "LessThanThreshold", 3000000000, local.database]
    cpu       = ["AWS/RDS", "CPUUtilization", "Average", "GreaterThanThreshold", 80, local.database]
  }
}

resource "aws_cloudwatch_metric_alarm" "service" {
  for_each            = local.alarms
  alarm_name          = "${local.name}-${each.key}"
  namespace           = each.value[0]
  metric_name         = each.value[1]
  statistic           = each.value[2]
  comparison_operator = each.value[3]
  threshold           = each.value[4]
  dimensions          = each.value[5]
  period              = 300
  evaluation_periods  = 2
  treat_missing_data  = "notBreaching"
  alarm_actions       = [aws_sns_topic.alerts.arn]
  ok_actions          = [aws_sns_topic.alerts.arn]
}
