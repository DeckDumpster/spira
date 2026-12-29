//! What a scheduler's read of the replies still to apply costs.

use testkit::scaling::{count, shape, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(tagv2w5)]
#[test]
fn the_pending_replies_are_read_without_the_archive() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("mail-scaling");
        history.seed_mail(&host.path().join("mail"));
        host
    });
    let got = shape("mail", |history, beads| {
        let root = hosts.at(history).path();
        let inbox = root.join("mail/concierge/new");
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();
        for n in 0..beads {
            let text = format!("Message-ID: <r{n}@spira>\nIn-Reply-To: <q{n}@spira>\n\nyes\n");
            std::fs::write(inbox.join(format!("r{n}")), text).unwrap();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (found, counts) =
            count(|| mail::reconcile::pending(&root.join("mail"), &root.join("state"), now));
        assert_eq!(found.len(), beads);
        counts
    });
    assert_eq!(got, Ok(()));
}
