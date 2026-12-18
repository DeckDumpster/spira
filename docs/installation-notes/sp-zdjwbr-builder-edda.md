# sp-zdjwbr: a builder session can run edda

`spira/runes/builder.rune` declares `RUNE_BINS="edda"`: a builder session's PATH gains the release's
`edda`, linked from `bin/`. A release that does not ship `edda` refuses the builder's start.
