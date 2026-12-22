# A test review must pass before an item enters a round

With `test_review_armed` on, an item whose tip adds or changes a test enters no round (cut, `queue round open`, `round stage`, `open-batch`) while its review is running, stands as a send-back, gave no verdict, or has not begun. A send-back or a no-verdict is returned to its builder ("the test review gave no verdict"). A gate PASS waits for a running review instead of ending it. The reviewer asks once more after an answer outside its form.

New metric `test_review_sendbacks_landed` (gate-tooling dashboard): send-backs that stood when their item landed. Expect 0.

A gate PASS used to end a running review at once; it now waits for it, up to `SPIRA_TEST_REVIEW_CUTOFF_SECS`. The reviewer's session asks a second time after an answer outside its form, so one review may run to that cutoff. A review that ends is picked up by the next cut or round open, not by a push.
