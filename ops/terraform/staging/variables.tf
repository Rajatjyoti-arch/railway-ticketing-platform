variable "account_id" {
  description = "The only AWS account this may change."
  type        = string
  validation {
    condition     = can(regex("^[0-9]{12}$", var.account_id))
    error_message = "Enter the 12-digit AWS account ID."
  }
}

variable "alert_email" {
  description = "Receives budget and service alerts. AWS sends a confirmation link first."
  type        = string
  validation {
    condition     = can(regex("^[^@ ]+@[^@ ]+[.][^@ ]+$", var.alert_email))
    error_message = "Enter an email address."
  }
}

variable "monthly_budget_usd" {
  description = "Alerts at 50%, 80% and 100% of this amount. It does not stop spending."
  type        = number
  validation {
    condition     = var.monthly_budget_usd >= 1
    error_message = "Set a monthly budget of at least 1 USD."
  }
}

variable "release" {
  description = "Git commit to run, already built by the project in build.tf. Leave empty on the first apply."
  type        = string
  default     = ""
  validation {
    condition     = var.release == "" || can(regex("^[a-f0-9]{40}$", var.release))
    error_message = "Give the full 40-character commit, not a branch or a short form."
  }
}

variable "source_repository" {
  description = "Public Git address that AWS builds the app from."
  type        = string
  default     = "https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git"
  validation {
    condition     = can(regex("^https://[A-Za-z0-9./_-]+$", var.source_repository))
    error_message = "Use a public https address without a password."
  }
}

variable "allowed_ips" {
  description = "Visitor addresses that may open the site. Empty refuses everyone."
  type        = list(string)
  default     = []
  validation {
    condition     = alltrue([for ip in var.allowed_ips : can(cidrhost("${ip}/32", 0)) || can(cidrhost("${ip}/128", 0))])
    error_message = "List single IPv4 or IPv6 addresses, without a network size."
  }
}

variable "public_site" {
  description = "Let anyone open the site, for a demonstration. Test money only."
  type        = bool
  default     = false
}

variable "stripe_enabled" {
  description = "Use Stripe test mode. Store all three values in the Stripe secret first."
  type        = bool
  default     = false
}

variable "database_password_version" {
  description = "Increase by one to set a new random database password."
  type        = number
  default     = 1
}

variable "app_copies" {
  description = "App copies behind the load balancer. Two keep the site open when one fails."
  type        = number
  default     = 2
  validation {
    # A release briefly doubles the copies, and each uses up to 17 database connections.
    condition     = contains([1, 2], var.app_copies)
    error_message = "Use 1 or 2. More need a larger database first."
  }
}

variable "database_standby" {
  description = "Keep a second database in another zone that takes over by itself. Doubles the database cost."
  type        = bool
  default     = true
}

variable "keep_data" {
  description = "Protect the database and passwords from removal. Turn off for a demonstration that is removed and created again."
  type        = bool
  default     = true
}

variable "backup_days" {
  description = "Days of automatic database backups. A free account may allow only 1."
  type        = number
  default     = 7
  validation {
    condition     = contains(range(1, 36), var.backup_days)
    error_message = "Keep between 1 and 35 days of backups."
  }
}
