# The backup bucket's retention. A bucket has one lifecycle configuration, so applying this
# replaces whole whatever the bucket has: compare the plan with the rules already there.
# <db>/files/, <db>/manifests/, archive/ and lease/ are reached by no rule, so they never expire.

terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

variable "bucket" {
  type        = string
  description = "The bucket spira.lc_backup_url names."
}

# Name a prefix only once latest/<prefix>/snapshot exists for it, or for the installation it moved
# to: until then its old snapshots may be the newest good ones, and these rules expire them.
variable "old_prefixes" {
  type        = list(string)
  description = "The prefixes that held snapshot/, sum/ and revlog/ before the kind came first in the key; \"\" is the bucket's root. A later move adds none."
}

locals {
  # Sums and runs are uploaded before their snapshot, so they expire a day after it.
  by_kind = {
    "hourly/"       = 7
    "hourly-chain/" = 8
    "daily/"        = 90
    "daily-chain/"  = 91
  }
  by_old_prefix = merge([
    for p in var.old_prefixes : {
      for folder, days in { "snapshot/" = 90, "sum/" = 91, "revlog/" = 91 } :
      (trim(p, "/") == "" ? folder : "${trim(p, "/")}/${folder}") => days
    }
  ]...)
  noncurrent_days = 7
}

resource "aws_s3_bucket_lifecycle_configuration" "backup" {
  bucket = var.bucket

  dynamic "rule" {
    for_each = merge(local.by_kind, local.by_old_prefix)
    content {
      id     = "expire-${rule.key}"
      status = "Enabled"
      filter {
        prefix = rule.key
      }
      expiration {
        days = rule.value
      }
      noncurrent_version_expiration {
        noncurrent_days = local.noncurrent_days
      }
    }
  }

  # The latest snapshot never expires; only the copies it replaced do.
  rule {
    id     = "replaced-latest"
    status = "Enabled"
    filter {
      prefix = "latest/"
    }
    noncurrent_version_expiration {
      noncurrent_days = local.noncurrent_days
    }
  }
}
