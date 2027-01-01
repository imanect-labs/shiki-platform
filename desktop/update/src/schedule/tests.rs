use super::*;
use crate::record::Attempt;

const NOW: u64 = 1_800_000_000;

fn free() -> Conditions {
    Conditions {
        since_input: Some(IDLE),
        window_visible: false,
        syncing: false,
        writing: false,
        approval: false,
        metered: None,
        on_battery: None,
    }
}

fn ready(announced: bool) -> Package {
    Package::Ready {
        version: Version::new(2, 0, 0),
        announced,
    }
}

fn checked(ago: u64) -> Record {
    let mut record = Record::default();
    record.checks.succeeded(NOW - ago);
    record
}

fn automatic(record: &Record, package: &Package, conditions: &Conditions) -> Plan {
    plan(true, Trigger::Automatic, record, package, conditions, NOW)
}

#[test]
fn disabled_means_no_action_and_no_timer() {
    for trigger in [
        Trigger::Automatic,
        Trigger::Quitting,
        Trigger::CheckRequested,
        Trigger::InstallRequested,
    ] {
        for package in [Package::None, Package::Offered, ready(true)] {
            let got = plan(false, trigger, &Record::default(), &package, &free(), NOW);
            assert_eq!(got, Plan::IDLE);
        }
    }
}

#[test]
fn checks_once_a_day() {
    let first = automatic(&Record::default(), &Package::None, &free());
    assert_eq!(first, Plan::now(Action::Check));
    let later = automatic(&checked(60), &Package::None, &free());
    assert_eq!(later, Plan::at(NOW - 60 + CHECK_EVERY));
    let next_day = automatic(&checked(CHECK_EVERY), &Package::None, &free());
    assert_eq!(next_day, Plan::now(Action::Check));
    // 時計が戻って、前の確認が先の時刻になっても、止まらない。
    let mut future = Record::default();
    future.checks.succeeded(NOW + 10 * CHECK_EVERY);
    assert_eq!(
        automatic(&future, &Package::None, &free()).action,
        Action::Check
    );
}

#[test]
fn nothing_happens_while_the_person_types_or_work_is_running() {
    let typing = Conditions {
        since_input: Some(Duration::from_secs(20)),
        ..free()
    };
    for package in [Package::None, Package::Offered, ready(false), ready(true)] {
        let got = automatic(&Record::default(), &package, &typing);
        assert_eq!(got.action, Action::Nothing, "{package:?}");
        assert!(got.wake_at.is_some_and(|at| at > NOW), "{package:?}");
    }
    let running = [
        Conditions {
            syncing: true,
            ..free()
        },
        Conditions {
            writing: true,
            ..free()
        },
        Conditions {
            approval: true,
            ..free()
        },
    ];
    for conditions in &running {
        for package in [Package::None, Package::Offered, ready(true)] {
            // 終わったら呼び直されるので、タイマーは置かない。
            assert_eq!(
                automatic(&Record::default(), &package, conditions),
                Plan::IDLE
            );
            let quit = plan(
                true,
                Trigger::Quitting,
                &Record::default(),
                &package,
                conditions,
                NOW,
            );
            assert_eq!(quit, Plan::IDLE);
        }
    }
}

#[test]
fn metered_and_battery_postpone_the_network() {
    let metered = Conditions {
        metered: Some(true),
        ..free()
    };
    let battery = Conditions {
        on_battery: Some(true),
        ..free()
    };
    for conditions in [&metered, &battery] {
        for package in [Package::None, Package::Offered] {
            let got = automatic(&Record::default(), &package, conditions);
            assert_eq!(got, Plan::at(NOW + LOOK_AGAIN));
        }
    }
    // 本人が押したときは待たせない。
    let pressed = plan(
        true,
        Trigger::CheckRequested,
        &Record::default(),
        &Package::None,
        &metered,
        NOW,
    );
    assert_eq!(pressed, Plan::now(Action::Check));
}

#[test]
fn installs_only_after_saying_so() {
    let record = checked(60);
    assert_eq!(
        automatic(&record, &ready(false), &free()),
        Plan::now(Action::Announce)
    );
    let quit = |package: &Package, conditions: &Conditions| {
        plan(true, Trigger::Quitting, &record, package, conditions, NOW)
    };
    assert_eq!(quit(&ready(false), &free()), Plan::IDLE);
    assert_eq!(quit(&ready(true), &free()), Plan::now(Action::Install));
    assert_eq!(
        automatic(&record, &ready(true), &free()),
        Plan::now(Action::Install)
    );
    // 終了のときに、確認やダウンロードは始めない。
    assert_eq!(quit(&Package::None, &free()), Plan::IDLE);
    assert_eq!(quit(&Package::Offered, &free()), Plan::IDLE);
}

#[test]
fn idle_installs_wait_for_a_hidden_window_and_power() {
    let record = checked(60);
    let short = Conditions {
        since_input: Some(Duration::from_secs(120)),
        ..free()
    };
    let got = automatic(&record, &ready(true), &short);
    assert_eq!(got, Plan::at(NOW + IDLE.as_secs() - 120));

    let shown = Conditions {
        window_visible: true,
        ..free()
    };
    let unknown = Conditions {
        since_input: None,
        ..free()
    };
    for conditions in [&shown, &unknown] {
        let got = automatic(&record, &ready(true), conditions);
        assert_eq!(got, Plan::at(NOW - 60 + CHECK_EVERY));
    }
    let battery = Conditions {
        on_battery: Some(true),
        ..free()
    };
    let got = automatic(&record, &ready(true), &battery);
    assert_eq!(got, Plan::at(NOW + LOOK_AGAIN));
}

#[test]
fn failures_wait_longer_each_time() {
    let waits: Vec<u64> = (1..=10).map(retry_after).collect();
    assert_eq!(waits[..4], [900, 1800, 3600, 7200]);
    assert_eq!(waits[7..], [LONGEST_RETRY; 3]);
    assert_eq!(retry_after(u32::MAX), LONGEST_RETRY);

    let mut record = Record::default();
    for failures in 1..4 {
        record.checks.failed(NOW);
        let got = automatic(&record, &Package::Offered, &free());
        assert_eq!(got, Plan::at(NOW + retry_after(failures)));
    }
}

#[test]
fn a_failed_install_is_retried_later() {
    let mut record = checked(60);
    record.attempt = Some(Attempt {
        version: Version::new(2, 0, 0),
        failures: 2,
        at: NOW,
        pending: false,
    });
    let got = automatic(&record, &ready(true), &free());
    assert_eq!(got, Plan::at(NOW + retry_after(2)));
    let quit = plan(true, Trigger::Quitting, &record, &ready(true), &free(), NOW);
    assert_eq!(quit, Plan::IDLE);
    // 本人が押したときと、別の版は待たせない。
    let pressed = plan(
        true,
        Trigger::InstallRequested,
        &record,
        &ready(true),
        &free(),
        NOW,
    );
    assert_eq!(pressed, Plan::now(Action::Install));
    let newer = Package::Ready {
        version: Version::new(2, 0, 1),
        announced: true,
    };
    assert_eq!(
        automatic(&record, &newer, &free()),
        Plan::now(Action::Install)
    );
}

#[test]
fn asking_to_check_never_installs() {
    let record = checked(60);
    let busy = Conditions {
        syncing: true,
        ..free()
    };
    for announced in [false, true] {
        for conditions in [&free(), &busy] {
            let package = ready(announced);
            let got = plan(
                true,
                Trigger::CheckRequested,
                &record,
                &package,
                conditions,
                NOW,
            );
            assert_eq!(got, Plan::now(Action::Check));
        }
    }
    // 取りかけの版が古くなっていても、本人の確認は取り直しから始める。
    let got = plan(
        true,
        Trigger::CheckRequested,
        &record,
        &Package::Offered,
        &free(),
        NOW,
    );
    assert_eq!(got, Plan::now(Action::Check));
    let got = plan(
        true,
        Trigger::InstallRequested,
        &record,
        &ready(true),
        &busy,
        NOW,
    );
    assert_eq!(got, Plan::IDLE);
}

#[test]
fn a_wait_under_a_second_is_not_a_timer_for_now() {
    let just_before = |limit: Duration| Conditions {
        since_input: Some(limit - Duration::from_millis(500)),
        ..free()
    };
    let got = automatic(&Record::default(), &Package::None, &just_before(TYPING));
    assert_eq!(got, Plan::at(NOW + 1));
    let got = automatic(&checked(60), &ready(false), &just_before(TYPING));
    assert_eq!(got, Plan::at(NOW + 1));
    let got = automatic(&checked(60), &ready(true), &just_before(IDLE));
    assert_eq!(got, Plan::at(NOW + 1));
}

/// 失敗した後に `Offered` を `None` へ戻せば、待ってから確認し直し、その後すぐ取りに行く。
#[test]
fn a_failed_download_goes_back_to_checking() {
    let mut record = Record::default();
    record.checks.failed(NOW);
    let waiting = automatic(&record, &Package::None, &free());
    assert_eq!(waiting, Plan::at(NOW + retry_after(1)));
    let later = NOW + retry_after(1);
    let ask = |package| plan(true, Trigger::Automatic, &record, &package, &free(), later);
    assert_eq!(ask(Package::None), Plan::now(Action::Check));
    assert_eq!(ask(Package::Offered), Plan::now(Action::Download));
}
