resource "aws_ecr_repository" "app" {
  name                 = local.name
  image_tag_mutability = "IMMUTABLE"
  force_delete         = !var.keep_data
  image_scanning_configuration { scan_on_push = true }
}

resource "aws_ecr_lifecycle_policy" "app" {
  repository = aws_ecr_repository.app.name
  policy = jsonencode({ rules = [{
    rulePriority = 1
    description  = "Keep ten images for rollback"
    selection    = { tagStatus = "any", countType = "imageCountMoreThan", countNumber = 10 }
    action       = { type = "expire" }
  }] })
}

resource "aws_cloudwatch_log_group" "app" {
  name              = "/${local.name}/app"
  retention_in_days = 30
}

# Terraform creates this empty. Add the values with the AWS command line, so they
# never enter Terraform state.
resource "aws_secretsmanager_secret" "stripe" {
  name                    = "${local.name}/stripe"
  description             = "JSON with secret_key, publishable_key and webhook_secret"
  recovery_window_in_days = var.keep_data ? 7 : 0
}

data "aws_iam_policy_document" "tasks" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["ecs-tasks.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [var.account_id]
    }
  }
}

# Used by AWS to start the container. The app itself receives no AWS permissions.
resource "aws_iam_role" "start" {
  name               = "${local.name}-start"
  assume_role_policy = data.aws_iam_policy_document.tasks.json
}

resource "aws_iam_role_policy" "start" {
  name = "start"
  role = aws_iam_role.start.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = "ecr:GetAuthorizationToken", Resource = "*" },
    { Effect = "Allow", Action = ["ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer"], Resource = aws_ecr_repository.app.arn },
    { Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.app.arn}:*" },
    { Effect = "Allow", Action = "secretsmanager:GetSecretValue", Resource = [aws_secretsmanager_secret.database.arn, aws_secretsmanager_secret.stripe.arn] },
  ] })
}

locals {
  database_environment = {
    PGHOST        = aws_db_instance.main.address
    PGUSER        = "railway"
    PGDATABASE    = "railway"
    PGSSLMODE     = "verify-full"
    PGSSLROOTCERT = "/etc/ssl/rds.pem"
  }
  app_environment = merge(local.database_environment, {
    AUTO_MIGRATE          = "false"
    EVENT_PIPELINE        = "off"
    TRUSTED_PROXY_IP      = aws_vpc.main.cidr_block
    CLIENT_ADDRESS_HEADER = "cloudfront-viewer-address"
    PUBLIC_URL            = "https://${aws_cloudfront_distribution.app.domain_name}"
    PAYMENT_PROVIDER      = var.stripe_enabled ? "stripe" : "simulated"
  })
  database_secret = [{ name = "PGPASSWORD", valueFrom = aws_secretsmanager_secret.database.arn }]
  stripe_secrets = var.stripe_enabled ? [for name in ["secret_key", "publishable_key", "webhook_secret"] : {
    name = "STRIPE_${upper(name)}", valueFrom = "${aws_secretsmanager_secret.stripe.arn}:${name}::"
  }] : []
  # Each release has two images. Tags cannot be moved, and the digest pins them as well.
  images = var.release == "" ? {} : { for name, found in data.aws_ecr_image.release : name => "${aws_ecr_repository.app.repository_url}@${found.image_digest}" }
  # `admin` updates the database and runs one-off commands such as grant-admin.
  tasks = {
    app       = { image = "app", command = [], memory = 512, environment = local.app_environment, secrets = concat(local.database_secret, local.stripe_secrets) }
    admin     = { image = "app", command = ["migrate"], memory = 512, environment = local.database_environment, secrets = local.database_secret }
    timetable = { image = "timetable", command = [], memory = 1024, environment = local.database_environment, secrets = local.database_secret }
  }
  containers = { for name, task in local.tasks : name => {
    name                   = "app"
    image                  = lookup(local.images, task.image, "")
    command                = task.command
    essential              = true
    readonlyRootFilesystem = true
    portMappings           = name == "app" ? [{ containerPort = local.port, hostPort = local.port, protocol = "tcp" }] : []
    environment            = [for key, value in task.environment : { name = key, value = value }]
    secrets                = task.secrets
    linuxParameters        = { capabilities = { drop = ["ALL"] } }
    stopTimeout            = 40
    logConfiguration = { logDriver = "awslogs", options = {
      "awslogs-group" = aws_cloudwatch_log_group.app.name, "awslogs-region" = "ap-south-1", "awslogs-stream-prefix" = name
    } }
  } }
}

data "aws_ecr_image" "release" {
  for_each        = toset(var.release == "" ? [] : ["app", "timetable"])
  repository_name = local.name
  image_tag       = "${each.key}-${var.release}"
}

resource "aws_ecs_cluster" "main" { name = local.name }

resource "aws_ecs_task_definition" "app" {
  for_each                 = var.release == "" ? {} : local.tasks
  family                   = "${local.name}-${each.key}"
  requires_compatibilities = ["FARGATE"]
  network_mode             = "awsvpc"
  cpu                      = 256
  memory                   = each.value.memory
  execution_role_arn       = aws_iam_role.start.arn
  # The app starts only after `migrate` succeeds. Copies that start together take turns.
  container_definitions = each.key != "app" ? jsonencode([local.containers[each.key]]) : jsonencode([
    merge(local.containers.admin, { name = "migrate", essential = false }),
    merge(local.containers.app, { dependsOn = [{ containerName = "migrate", condition = "SUCCESS" }] }),
  ])
  depends_on = [aws_iam_role_policy.start, aws_secretsmanager_secret_version.database]
}

resource "aws_ecs_service" "app" {
  count                              = var.release == "" ? 0 : 1
  name                               = "app"
  cluster                            = aws_ecs_cluster.main.id
  task_definition                    = aws_ecs_task_definition.app["app"].arn
  desired_count                      = var.app_copies
  launch_type                        = "FARGATE"
  deployment_minimum_healthy_percent = 100
  deployment_maximum_percent         = 200
  # The database update runs first, so give a new copy time before judging it.
  health_check_grace_period_seconds = 120
  deployment_circuit_breaker {
    enable   = true
    rollback = true
  }
  network_configuration {
    subnets          = aws_subnet.app[*].id
    security_groups  = [aws_security_group.app.id]
    assign_public_ip = true
  }
  load_balancer {
    target_group_arn = aws_lb_target_group.app.arn
    container_name   = "app"
    container_port   = local.port
  }
  depends_on = [aws_lb_listener.app]
}
