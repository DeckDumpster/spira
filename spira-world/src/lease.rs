//! `world start`'s wait for the active-installation lease. It takes nothing over by itself: a
//! lease another installation holds is waited out in front of the operator, who can stop it.

use std::time::Duration;

const ASK_EVERY: u64 = 10;

/// The seconds lc-serve's refusal says are left before the lease can be taken.
fn seconds_left(refusal: &str) -> Option<u64> {
    refusal
        .split_once("it can be taken in ")?
        .1
        .split_once(" seconds")?
        .0
        .parse()
        .ok()
}

/// Asks `spira-lc lease acquire` (`ask`: exit code and answer) until it is ours or refused for
/// any reason that waiting does not cure.
pub fn take(
    mut ask: impl FnMut() -> Result<(i32, String), String>,
    mut sleep: impl FnMut(Duration),
    mut say: impl FnMut(&str),
) -> Result<(), String> {
    let mut before: Option<u64> = None;
    loop {
        let (code, said) = ask()?;
        if code == 0 {
            say(said.trim());
            return Ok(());
        }
        let Some(left) = seconds_left(&said) else {
            return Err(said.trim().to_string());
        };
        if before.is_some_and(|before| left > before) {
            say("its holder has extended the lease: the wait starts over");
        }
        before = Some(left);
        say(&format!(
            "{} (waiting {}:{:02}; Ctrl-C leaves the world as it is)",
            said.trim(),
            left / 60,
            left % 60
        ));
        sleep(Duration::from_secs(left.clamp(1, ASK_EVERY)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(left: u64) -> Result<(i32, String), String> {
        Ok((
            3,
            format!("refused: installation a holds the lease; it can be taken in {left} seconds"),
        ))
    }

    #[test_id(twlse0a)]
    #[test]
    fn a_held_lease_is_counted_down_and_any_other_refusal_ends_the_wait() {
        let mut answers = [
            refusal(12),
            refusal(2),
            refusal(590),
            Ok((0, "held".into())),
        ]
        .into_iter();
        let (mut slept, mut said) = (Vec::new(), Vec::new());
        take(
            || answers.next().unwrap(),
            |d| slept.push(d.as_secs()),
            |line| said.push(line.to_string()),
        )
        .unwrap();
        assert_eq!(slept, [10, 2, 10]);
        assert!(said[0].contains("waiting 0:12"), "{said:?}");
        assert!(said[2].contains("starts over"), "{said:?}");

        let behind = take(
            || Ok((3, "refused: this installation's store is behind".into())),
            |_| panic!("waited on a refusal waiting cannot cure"),
            |_| {},
        );
        assert_eq!(
            behind.unwrap_err(),
            "refused: this installation's store is behind"
        );
    }
}
