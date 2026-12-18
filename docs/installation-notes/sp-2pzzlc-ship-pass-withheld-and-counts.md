# sp-2pzzlc: the shipping pass says why it withheld a file, and ends with counts

`dwarf ship-pass` prints one line per withheld file naming the job, attempt, file and cause: `no input`,
`refused` (the scrubber's own text follows), `failed` (its error follows) or an upload error. When it tried
any file it ends with `ship-pass: uploaded N, already there N, withheld N (<cause> N, ...)`. A withheld
attempt still gets no `shipped` entry, so the next pass tries it again; the exit code is unchanged.
