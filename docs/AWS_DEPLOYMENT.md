# Deploy the private test site to AWS

**Status: tested without an AWS account, never deployed.** On every push, GitHub builds both images, starts them with a new database and the full timetable, checks the [Terraform files](../ops/terraform/staging) with mocked tests, and runs the deployment script against an imitation of AWS. A first real deployment can still uncover problems, so allow time for it.

This creates a **test site** in Mumbai (`ap-south-1`) with two sizes:

| | Demonstration | Full |
| --- | --- | --- |
| Who can open it | Anyone with the link | Only listed internet addresses |
| App copies and standby database | One copy, no standby | Two copies, and a standby in a second zone |
| Backups | 1 day | 7 days |
| Can be removed and created again | Yes, with its data deleted each time | Protected against removal |
| Cost for a whole month | About $50–56 | About $81–87 |

Neither is a production setup.

```mermaid
flowchart LR
  V["Visitors"] -->|HTTPS| C["CloudFront and visitor gate"]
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

The demonstration size costs about $50–56. The site then stops when the app or the database fails. Each release also takes some minutes on a [build machine](https://aws.amazon.com/codebuild/pricing/) at $0.01 a minute.

Logs ($0.67 per GB), CloudFront traffic, extra backup storage and image storage are small for a test site but not zero. Sources: AWS price lists for [Fargate](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonECS/current/ap-south-1/index.csv), [RDS](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonRDS/current/ap-south-1/index.csv), [load balancing](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AWSELB/current/ap-south-1/index.csv), [addresses](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonVPC/current/ap-south-1/index.csv), [secrets](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AWSSecretsManager/current/ap-south-1/index.csv) and [alarms](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonCloudWatch/current/ap-south-1/index.csv).

**The budget only sends emails. It does not stop spending.** It counts what the site costs before credits, so on a free account it also warns you how fast the credits are going. To stop charges, follow [Remove everything](#remove-everything).

## Free plan for a new AWS account

If you have never had an AWS account, you can run the demonstration without paying. AWS's pages said this on 26 December 2026:

- New customers get [$100 in credits, and up to $100 more](https://aws.amazon.com/free/free-tier-faqs/) for trying certain services. [Each activity earns $20](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/free-tier-plans-activities.html), and creating a budget and a database are two of them.
- Most new customers do not need a payment card. AWS may ask for one to confirm who you are.
- The plan ends after 6 months, or when the credits run out. **AWS then suspends the account and the site goes offline.** The data is erased 90 days later unless you upgrade.
- You are not charged unless you upgrade to the paid plan. Upgrading cannot be undone.
- At $50–56 a month the credits last about 2 to 4 months. Remove the site between demonstrations to stretch them.
- [Mumbai is the region](https://docs.aws.amazon.com/accounts/latest/reference/project-regions.html) for accounts with an address in India. These files work only there.
- The free plan [does not allow a standby database](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Welcome.html). It may also limit backups, so the demonstration keeps 1 day.

Every service used here is on AWS's [list for the free plan](https://docs.aws.amazon.com/accounts/latest/reference/supported-services-sign-up-new.html), and none of the actions it needs are in the [published restrictions](https://docs.aws.amazon.com/accounts/latest/reference/scps-and-rcps-for-projects.html). Nobody has tried it yet, so a first deployment can still meet a limit.

**Open the account only when you are ready to deploy**, because the 6 months start that day.

## Put the demonstration online

Everything runs in the browser. You do not need Docker, Terraform or an access key.

1. **Create the account** at [aws.amazon.com](https://aws.amazon.com/free/) with an address in India. Turn on multi-factor sign-in. Do not use an account that holds other work.

2. **Open [CloudShell](https://docs.aws.amazon.com/cloudshell/latest/userguide/getting-started.html)**, the terminal button at the top of the AWS page. Check that the region beside it says Mumbai. Then run:

   ```sh
   git clone --depth 1 https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
   railway-ticketing-platform/ops/terraform/staging/railpass.sh up
   ```

3. **Answer its questions.** It asks for an email address for spending alerts, builds the app, shows everything it will create and waits for you to type `yes`. The build uses some cents of your credits before that question. Allow about 40 minutes the first time. CloudShell closes after [20 to 30 minutes](https://docs.aws.amazon.com/cloudshell/latest/userguide/limits.html) without a key press, so press Enter now and then. If it does close, run the same command again. It may ask you to run `railpass.sh unlock` first. AWS may not let a very new account build yet. The script then says how to ask for it.

4. **Open the address it prints.** The site has every train in the [Indian timetable](TIMETABLE.md). Its data is for a personal demonstration, not for a business. Confirm the alert subscription in your email.

5. **Make yourself administrator, if you want.** Create an account on the site, copy the account ID from My trips, then run `railpass.sh admin EMAIL ACCOUNT_ID`.

Your settings and the record of what was created are kept in a private storage bucket in your AWS account, named `railpass-staging-records-` and your account number. They hold no passwords. You can therefore update or remove the site from a new CloudShell: clone the project again and run the script. **Do not delete that bucket while the site exists**, because removing the site by hand is slow.

### See whether it runs and what it costs

`railpass.sh status` prints the address, the running app copies and the cost of this month before credits. AWS counts the whole account and adds costs some hours late.

### Take it offline and bring it back

```sh
railway-ticketing-platform/ops/terraform/staging/railpass.sh down
```

This **permanently deletes the site and its data** and stops the charges. If it says that something is left, wait ten minutes and run it again. Check the billing page the next day. Run `up` to create it again, at a new address.

### Update it

Run `git pull` in the project folder, then `railpass.sh up`. A new version that fails its health checks is rolled back automatically. To return to an older version yourself, check out that commit and run `up` again. The older app accepts the newer database, as long as the migration followed the [schema release rule](OPERATIONS.md#schema-releases).

## Use the full size

This needs the paid plan. Before the first `up`, save this as `ops/terraform/staging/terraform.tfvars`:

```hcl
account_id         = "123456789012" # Your AWS account number
alert_email        = "you@example.com"
monthly_budget_usd = 90
app_copies         = 2
database_standby   = true
backup_days        = 7
keep_data          = true
public_site        = false
allowed_ips        = ["203.0.113.7"] # Your address. Add an IPv6 address if you have one.
```

From your own computer, use AWS CLI 2.32 or later and sign in with [`aws login`](https://docs.aws.amazon.com/sdkref/latest/guide/feature-login-credentials.html), which saves no long-term keys. If Terraform does not find them, add this to `~/.aws/config` and run `export AWS_PROFILE=railpass`:

```ini
[profile railpass]
region = ap-south-1
credential_process = aws configure export-credentials --profile default
```

To change a setting later, edit that file and run `railpass.sh up`. To remove the full size, set `keep_data = false`, run `railpass.sh up`, then `railpass.sh down`. Take a [snapshot](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/USER_CreateSnapshot.html) first if you need the data.

## Turn on Stripe test payments

Finish the [Stripe checks](INTEGRATIONS.md#stripe-cards) with **test** keys only. In Stripe, add a webhook for `https://YOUR_SITE/v1/stripe/webhooks`. Then save this JSON to a private file:

```json
{"secret_key": "sk_test_…", "publishable_key": "pk_test_…", "webhook_secret": "whsec_…"}
```

```sh
aws secretsmanager put-secret-value --region ap-south-1 \
  --secret-id railpass-staging/stripe --secret-string file://stripe.json
rm stripe.json
```

Add `stripe_enabled = true` to `terraform.tfvars` and run `railpass.sh up`.

## Check the deployment

- With `public_site = false`, the site returns 403 to an address that is not listed.
- `/metrics` and `/health/ready` return 403 through the site address.
- Two visitors on different connections do not share one request limit. If they do, the visitor address is not reaching the app.
- Book, pay, cancel and refund one trip. Stop the running task during a payment and confirm that it still settles once.
- Restore a backup to a new database and compare the bookings. Then delete the restored copy, because it costs money.

## Before production

Add your own domain, a web application firewall, a database user with fewer rights than the owner, and a second AWS account for backups. Test a restore and a full outage. The [launch plan](LAUNCH_PLAN.md) lists the business requirements.
