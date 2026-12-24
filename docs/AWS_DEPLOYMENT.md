# Deploy the private test site to AWS

**Status: written and tested offline, never deployed.** The [Terraform files](../ops/terraform/staging) pass validation and mocked tests. A first real deployment can still uncover problems, so allow time for it.

This creates a **test site** in Mumbai (`ap-south-1`) for a few people. Two app copies share the load, and a standby database in a second zone takes over by itself. It is still not a production setup, and only listed internet addresses can open the site.

```mermaid
flowchart LR
  V["Listed visitors"] -->|HTTPS| C["CloudFront and visitor gate"]
  S["Stripe webhooks"] -->|HTTPS| C
  C -->|AWS network| L["Private load balancer"]
  L --> A["App copy, zone 1"]
  L --> B["App copy, zone 2"]
  A -->|Verified TLS| D[("Private PostgreSQL")]
  B -->|Verified TLS| D
  D -.->|Copies every write| E[("Standby, zone 2")]
```

## Monthly cost

Prices are AWS's public list prices for Mumbai, read on 23 and 24 December 2026, for a site running all month (730 hours). They exclude tax and any free tier or credits.

| Item | Calculation | USD |
| --- | --- | ---: |
| Load balancer | 730 h × $0.0239 | 17.45 |
| Load balancer usage | Up to 730 h × $0.008 at low traffic | 0–5.84 |
| Database with standby, `db.t4g.micro` | 730 h × $0.042 | 30.66 |
| Database storage with standby | 20 GB × $0.262 | 5.24 |
| Two app containers | 2 × (0.25 vCPU × $0.04256 and 0.5 GB × $0.004655), × 730 h | 18.94 |
| Public addresses for the app | 2 × 730 h × $0.005 | 7.30 |
| Two stored secrets | 2 × $0.40 | 0.80 |
| Five alarms | 5 × $0.10 | 0.50 |
| **Total** | | **about 81–87** |

For a short test, `app_copies = 1` and `database_standby = false` bring this to about $50–56, and the site then stops when a copy or the database fails.

Logs ($0.67 per GB), CloudFront traffic, extra backup storage and image storage are small for a test site but not zero. Sources: AWS price lists for [Fargate](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonECS/current/ap-south-1/index.csv), [RDS](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonRDS/current/ap-south-1/index.csv), [load balancing](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AWSELB/current/ap-south-1/index.csv), [addresses](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonVPC/current/ap-south-1/index.csv), [secrets](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AWSSecretsManager/current/ap-south-1/index.csv) and [alarms](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonCloudWatch/current/ap-south-1/index.csv).

**The budget only sends emails. It does not stop spending.** To stop charges, follow [Remove everything](#remove-everything).

## Before you start

- A separate AWS account, not one that holds other work. Turn on MFA and do not use the root user or its keys.
- Terraform 1.11 or later, the AWS CLI, and Docker.
- Short-lived AWS credentials, for example from `aws sso login`.

Create `ops/terraform/staging/terraform.tfvars`. Git ignores this file.

```hcl
account_id         = "123456789012"
alert_email        = "you@example.com"
monthly_budget_usd = 90
allowed_ips        = ["203.0.113.7"] # Your address. Add an IPv6 address if you have one.
```

Terraform records what it created in `terraform.tfstate`. Keep that file private and backed up. It holds no passwords, but losing it makes updates and removal much harder.

## Deploy

Run these from `ops/terraform/staging`.

1. **Create the budget alert first**, before anything that costs money.

   ```sh
   terraform init
   terraform apply -target=aws_budgets_budget.monthly
   ```

2. **Create everything except the app.** Read the plan before you type `yes`. Charges start here.

   ```sh
   terraform apply
   ```

   Confirm the alert subscription in your email.

3. **Build and upload the app.**

   ```sh
   REPO=$(terraform output -raw repository)
   TAG=$(git rev-parse --short HEAD)
   aws ecr get-login-password --region ap-south-1 | docker login --username AWS --password-stdin "${REPO%/*}"
   docker build --platform linux/amd64 -t "$REPO:$TAG" ../../..
   docker push "$REPO:$TAG"
   docker inspect --format '{{index .RepoDigests 0}}' "$REPO:$TAG"
   ```

   Put the last line in `terraform.tfvars` as `image = "…@sha256:…"`.

4. **Prepare the database before starting the app.** The app refuses to start on an outdated database.

   ```sh
   terraform apply -target='aws_ecs_task_definition.app["migrate"]'
   run_task() {
     TASK=$(aws ecs run-task --region ap-south-1 --launch-type FARGATE \
       --cluster "$(terraform output -raw cluster)" --task-definition railpass-staging-migrate \
       --network-configuration "awsvpcConfiguration={subnets=[$(terraform output -raw app_subnets)],securityGroups=[$(terraform output -raw app_security_group)],assignPublicIp=ENABLED}" \
       "$@" --query 'tasks[0].taskArn' --output text)
     aws ecs wait tasks-stopped --region ap-south-1 --cluster "$(terraform output -raw cluster)" --tasks "$TASK"
     aws ecs describe-tasks --region ap-south-1 --cluster "$(terraform output -raw cluster)" --tasks "$TASK" \
       --query 'tasks[0].containers[0].exitCode'
   }
   run_task
   ```

   Continue only if it prints `0`. Otherwise read the `migrate` log stream in `/railpass-staging/app`.

5. **Start the app** and open the site.

   ```sh
   terraform apply
   terraform output -raw site
   ```

6. **Make yourself administrator.** Create an account on the site, copy the account ID from My trips, then run:

   ```sh
   run_task --overrides '{"containerOverrides":[{"name":"app","command":["grant-admin","you@example.com","ACCOUNT_ID"]}]}'
   ```

   The site starts with no trains. Publish one on the Administration page.

## Turn on Stripe test payments

Finish the [Stripe checks](INTEGRATIONS.md#stripe-cards) with **test** keys only. In Stripe, add a webhook for `https://YOUR_SITE/v1/stripe/webhooks`. Then save this JSON to a private file:

```json
{"secret_key": "sk_test_…", "publishable_key": "pk_test_…", "webhook_secret": "whsec_…"}
```

```sh
aws secretsmanager put-secret-value --region ap-south-1 \
  --secret-id "$(terraform output -raw stripe_secret)" --secret-string file://stripe.json
rm stripe.json
```

Set `stripe_enabled = true` and apply.

## Check the deployment

- From an address that is not listed, the site returns 403.
- `/metrics` and `/health/ready` return 403 through the site address.
- Two visitors on different connections do not share one request limit. If they do, the visitor address is not reaching the app.
- Book, pay, cancel and refund one trip. Stop the running task during a payment and confirm that it still settles once.
- Restore a backup to a new database and compare the bookings. Then delete the restored copy, because it costs money.

## Update and roll back

Repeat steps 3 to 5 with the new image. Keep the previous `image` value. To roll back, restore it and run `terraform apply`. The previous app accepts the newer database, as long as the migration followed the [schema release rule](OPERATIONS.md#schema-releases). A new task that fails its health checks is rolled back automatically.

## Remove everything

This **permanently deletes the site and its data**, except for one final database snapshot.

```sh
aws rds modify-db-instance --region ap-south-1 --db-instance-identifier railpass-staging --no-deletion-protection --apply-immediately
aws ecr batch-delete-image --region ap-south-1 --repository-name railpass-staging \
  --image-ids "$(aws ecr list-images --region ap-south-1 --repository-name railpass-staging --query 'imageIds' --output json)"
terraform destroy
```

Afterwards, delete the `railpass-staging-final` snapshot if you do not need it, and check the billing page the next day.

## Before production

Add your own domain, a web application firewall, a database user with fewer rights than the owner, remote Terraform state with locking, and a second AWS account for backups. Test a restore and a full outage. The [launch plan](LAUNCH_PLAN.md) lists the business requirements.
