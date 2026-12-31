output "site" { value = "https://${aws_cloudfront_distribution.app.domain_name}" }
output "repository" { value = aws_ecr_repository.app.repository_url }
output "cluster" { value = aws_ecs_cluster.main.name }
output "app_subnets" { value = join(",", aws_subnet.app[*].id) }
output "app_security_group" { value = aws_security_group.app.id }
output "stripe_secret" { value = aws_secretsmanager_secret.stripe.name }
output "app_task" { value = one(aws_ecs_service.app[*].task_definition) }
