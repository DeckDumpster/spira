# steward-overruled

Holds, for each product whose steward returns of the last 30 days include at least 10 and more than one in ten
overruled, a condition on `watch/steward-overruled/<product>`. It names the product, the overruled returns and the
items they were on, and says that the steward's prompt and that product's brief are what get fixed. It clears when the
share falls back.

It is woken by the store change that records a return (`steward-verdict`, `steward-draft-return`) or an overrule
(`steward-overrule`), never by an interval, and again when the oldest counted return leaves the window. A return is
a draft's or a submitted tip's; an overrule is a fact whose first word is the same digest or tip as the return it
overrules, recorded on the same item.
