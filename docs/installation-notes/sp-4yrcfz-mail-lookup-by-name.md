# sp-4yrcfz: mail is found by its filename, and the archive is pruned

- New key `SPIRA_MAIL_ARCHIVE_KEEP` (seconds, default 7776000 = 90 days, `0` keeps all). The `mail.tidy` archive step now deletes archived mail older than this, up to 500 a pass, unless a bead it names is not closed. `mail.tidy` also reads `SPIRA_MAIL_INDEX`.
- A message is now found by its filename, which is derived from its Message-ID. Mail from `mail send` already carries its filename as its id, so asks and questions sent before the upgrade are still found. Mail delivered by `sendmail` or the SMTP listener before the upgrade is named otherwise: a reply to it is delivered as a reply to an unknown id (nothing marked replied), and the SMTP duplicate check does not see it.
- Archiving now links a reply younger than three days into `<mail>/archive/replies/`, the only part of the archive `mail.answers` reads. A reply archived before the upgrade and not yet applied is not applied.
