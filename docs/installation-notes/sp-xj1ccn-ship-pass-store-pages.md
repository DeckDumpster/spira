# sp-xj1ccn: the shipping pass reads the store in pages

`dwarf ship-pass` asks `spira-lc` about at most 100 job ids per read, and only about jobs it has to
decide on. A page that cannot be read keeps only its own logs as "store unreadable". No setting changes.
