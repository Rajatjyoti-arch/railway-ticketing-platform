# Plans against imitation providers. Nothing is created and no account is contacted.
mock_provider "aws" {
  override_during = plan
  mock_data "aws_iam_policy_document" { defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" } }
  mock_data "aws_availability_zones" { defaults = { names = ["ap-south-1a", "ap-south-1b"] } }
  mock_resource "aws_secretsmanager_secret" { defaults = { arn = "arn:aws:secretsmanager:ap-south-1:123456789012:secret:test-abcdef" } }
  mock_data "aws_ecr_image" { defaults = { image_digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" } }
  mock_resource "aws_ecr_repository" { defaults = { repository_url = "123456789012.dkr.ecr.ap-south-1.amazonaws.com/test", arn = "arn:aws:ecr:ap-south-1:123456789012:repository/test" } }
  mock_resource "aws_cloudwatch_log_group" { defaults = { arn = "arn:aws:logs:ap-south-1:123456789012:log-group:test" } }
  mock_resource "aws_iam_role" { defaults = { arn = "arn:aws:iam::123456789012:role/test" } }
  mock_resource "aws_sns_topic" { defaults = { arn = "arn:aws:sns:ap-south-1:123456789012:test" } }
  mock_resource "aws_db_instance" { defaults = { address = "database.example", identifier = "test" } }
  mock_resource "aws_lb" { defaults = { arn = "arn:aws:elasticloadbalancing:ap-south-1:123456789012:loadbalancer/app/test/1", arn_suffix = "app/test/1", dns_name = "internal.example" } }
  mock_resource "aws_lb_target_group" { defaults = { arn = "arn:aws:elasticloadbalancing:ap-south-1:123456789012:targetgroup/test/1", arn_suffix = "targetgroup/test/1" } }
  mock_resource "aws_cloudfront_distribution" { defaults = { domain_name = "test.cloudfront.net" } }
  mock_resource "aws_cloudfront_function" { defaults = { arn = "arn:aws:cloudfront::123456789012:function/test" } }
  mock_resource "aws_ecs_task_definition" { defaults = { arn = "arn:aws:ecs:ap-south-1:123456789012:task-definition/test:1" } }
  mock_resource "aws_ecs_cluster" { defaults = { id = "arn:aws:ecs:ap-south-1:123456789012:cluster/test" } }
  mock_resource "aws_security_group" { defaults = { id = "sg-test" } }
}
mock_provider "random" {}

variables {
  account_id         = "123456789012"
  alert_email        = "owner@example.com"
  monthly_budget_usd = 75
  release            = "0123456789abcdef0123456789abcdef01234567"
}

run "database_is_private_encrypted_and_recoverable" {
  command = plan
  assert {
    condition = (
      !aws_db_instance.main.publicly_accessible && aws_db_instance.main.storage_encrypted &&
      aws_db_instance.main.backup_retention_period >= 7 && aws_db_instance.main.deletion_protection &&
      !aws_db_instance.main.skip_final_snapshot
    )
    error_message = "Keep the database private, encrypted, backed up and protected from deletion."
  }
  assert {
    condition     = contains([for p in aws_db_parameter_group.main.parameter : "${p.name}=${p.value}"], "rds.force_ssl=1")
    error_message = "Refuse unencrypted database connections."
  }
  assert {
    condition     = aws_vpc_security_group_ingress_rule.database.cidr_ipv4 == null && aws_vpc_security_group_ingress_rule.database.from_port == 5432
    error_message = "Only app tasks may reach the database."
  }
  assert {
    condition     = length(aws_route_table.private.route) == 0
    error_message = "The private subnets must have no route out."
  }
}

run "visitors_enter_only_through_cloudfront" {
  command = plan
  assert {
    condition = (
      aws_lb.app.internal && aws_vpc_security_group_ingress_rule.balancer.cidr_ipv4 == null &&
      aws_vpc_security_group_ingress_rule.app.cidr_ipv4 == null &&
      one(aws_cloudfront_distribution.app.default_cache_behavior).viewer_protocol_policy == "redirect-to-https"
    )
    error_message = "Neither the load balancer nor the app may accept direct internet traffic."
  }
  assert {
    condition     = strcontains(aws_cloudfront_function.gate.code, "var allowed = [];")
    error_message = "With no addresses listed, the site must refuse everyone."
  }
}

run "opens_to_everyone_only_when_asked" {
  command = plan
  variables { public_site = true }
  assert {
    condition     = strcontains(aws_cloudfront_function.gate.code, "var allowed = [\"*\"];")
    error_message = "A public site must admit every visitor."
  }
}

run "app_has_no_aws_access_and_no_secret_in_plain_text" {
  command = plan
  variables { stripe_enabled = true }
  assert {
    condition = alltrue([for task in aws_ecs_task_definition.app : task.task_role_arn == null &&
      alltrue([for c in jsondecode(task.container_definitions) : c.readonlyRootFilesystem &&
      !anytrue([for e in c.environment : can(regex("PASSWORD|SECRET|KEY", e.name))])])
    ])
    error_message = "Pass secrets by reference, keep the filesystem read-only and grant the app no AWS role."
  }
  assert {
    condition = (
      [for c in jsondecode(aws_ecs_task_definition.app["app"].container_definitions) : "${c.name}:${length(c.secrets)}"] == ["migrate:1", "app:4"] &&
      alltrue([for name in ["admin", "timetable"] : length(jsondecode(aws_ecs_task_definition.app[name].container_definitions)[0].secrets) == 1])
    )
    error_message = "Only the app may receive the Stripe keys."
  }
  assert {
    condition     = alltrue([for s in concat(jsondecode(aws_iam_role_policy.start.policy).Statement, jsondecode(aws_iam_role_policy.build.policy).Statement) : s.Resource != "*" || s.Action == "ecr:GetAuthorizationToken"])
    error_message = "Limit the start and build roles to this deployment's resources."
  }
}

run "first_apply_creates_no_running_app" {
  command = plan
  variables { release = "" }
  assert {
    condition     = length(aws_ecs_service.app) == 0 && length(aws_ecs_task_definition.app) == 0
    error_message = "Without an image there is nothing to run."
  }
}

run "rejects_unpinned_images" {
  command = plan
  variables { release = "latest" }
  expect_failures = [var.release]
}

run "runs_the_exact_image_after_updating_the_database" {
  command = plan
  assert {
    condition = alltrue([for task in aws_ecs_task_definition.app : alltrue([for c in jsondecode(task.container_definitions) :
    can(regex("/test@sha256:[a-f0-9]{64}$", c.image))])])
    error_message = "Pin every container by digest."
  }
  assert {
    condition = (
      jsondecode(aws_ecs_task_definition.app["app"].container_definitions)[0].command == ["migrate"] &&
      jsondecode(aws_ecs_task_definition.app["app"].container_definitions)[1].dependsOn == [{ containerName = "migrate", condition = "SUCCESS" }]
    )
    error_message = "The app must wait for the database update to succeed."
  }
}

run "rejects_a_source_address_with_a_password" {
  command = plan
  variables { source_repository = "https://user:secret@example.com/app.git" }
  expect_failures = [var.source_repository]
}

run "rejects_whole_networks" {
  command = plan
  variables { allowed_ips = ["0.0.0.0/0"] }
  expect_failures = [var.allowed_ips]
}

run "survives_losing_one_app_copy_or_one_zone" {
  command = plan
  assert {
    condition = (
      aws_ecs_service.app[0].desired_count == 2 && aws_db_instance.main.multi_az &&
      aws_ecs_service.app[0].deployment_minimum_healthy_percent == 100 &&
      length(aws_subnet.app) == 2 && aws_subnet.app[0].availability_zone != aws_subnet.app[1].availability_zone
    )
    error_message = "Run two app copies across two zones, with a standby database."
  }
}

run "can_run_cheaply" {
  command = plan
  variables {
    app_copies       = 1
    database_standby = false
  }
  assert {
    condition     = aws_ecs_service.app[0].desired_count == 1 && !aws_db_instance.main.multi_az
    error_message = "A short test must be able to avoid the extra cost."
  }
}

run "a_demonstration_can_be_removed_and_created_again" {
  command = plan
  variables {
    keep_data   = false
    backup_days = 1
  }
  assert {
    condition = (
      !aws_db_instance.main.deletion_protection && aws_db_instance.main.skip_final_snapshot &&
      aws_db_instance.main.backup_retention_period == 1 && aws_ecr_repository.app.force_delete &&
      aws_secretsmanager_secret.database.recovery_window_in_days == 0 && aws_secretsmanager_secret.stripe.recovery_window_in_days == 0
    )
    error_message = "Nothing may survive removal, because a leftover name blocks the next deployment."
  }
}

run "refuses_to_run_without_backups" {
  command = plan
  variables { backup_days = 0 }
  expect_failures = [var.backup_days]
}

run "rejects_more_copies_than_the_database_can_serve" {
  command = plan
  variables { app_copies = 3 }
  expect_failures = [var.app_copies]
}

run "keeps_only_public_answers_at_the_edge" {
  command = plan
  assert {
    condition = (
      toset([for b in aws_cloudfront_distribution.app.ordered_cache_behavior : b.path_pattern]) == toset(["/v1/stations", "/assets/*"]) &&
      alltrue([for b in aws_cloudfront_distribution.app.ordered_cache_behavior : length(b.function_association) == 1])
    )
    error_message = "Cache only the station list and site files, always behind the visitor gate."
  }
}

run "warns_about_spending_that_credits_still_cover" {
  command = plan
  assert {
    condition     = !one(aws_budgets_budget.monthly.cost_types).include_credit
    error_message = "A budget that subtracts credits stays silent on a free account until they run out."
  }
}

run "gives_a_new_copy_time_to_update_the_database" {
  command = plan
  assert {
    condition     = aws_ecs_service.app[0].health_check_grace_period_seconds >= 60
    error_message = "Without time to start, AWS stops new copies before they answer."
  }
}
