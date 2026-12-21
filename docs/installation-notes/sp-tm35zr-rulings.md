# sp-tm35zr: rulings record the decisions they answer

`rule.sh enact` takes `--answers "<decision>"` and `--case "<words>"`, and `rule.sh point <slug> --at <path>
--words "<words>" --answers "<decision>"` enters a ruling that lives elsewhere. Both are stored in a new
key, `ruling-law-<slug>`, which an older release reads as no statute (its wiki page lists it under "Other
memories", like any other key). Nothing needs migrating. An entry gains its
sentences when it is next amended; `point` on an existing statute adds them without touching its text.
