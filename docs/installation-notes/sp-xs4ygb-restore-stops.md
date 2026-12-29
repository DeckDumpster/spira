Reservations, repository stops, halts and drains now travel with the control store's off-box backup, and the
first `lc-serve` to open a restored store puts them back. A restore from a backup made before this refuses to
start work until `world start --without-restored-stops "<why>"`. After updating, let `lc-serve` run and ship
once, so that the newest backup carries them. See "Backups and restore" in `docs/operating.md`.
