//! Signals: sets, pending order, dispositions, default actions, exec rules.

use rkos_proc::{
    bit_of, clear_pending, deliverable, is_pending, pending, raise, raise_number, take_pending,
    unblockable, DefaultAction, Delivery, Errno, SigSet, Signal, SignalAction, SignalState,
    MAX_SIG, MIN_SIG, SA_RESTART, SIG_BLOCK, SIG_DFL, SIG_IGN, SIG_SETMASK, SIG_UNBLOCK,
};

#[test]
fn signal_numbers_match_linux() {
    assert_eq!(Signal::SigInt.number(), 2);
    assert_eq!(Signal::SigQuit.number(), 3);
    assert_eq!(Signal::SigIll.number(), 4);
    assert_eq!(Signal::SigBus.number(), 7);
    assert_eq!(Signal::SigKill.number(), 9);
    assert_eq!(Signal::SigSegv.number(), 11);
    assert_eq!(Signal::SigPipe.number(), 13);
    assert_eq!(Signal::SigTerm.number(), 15);
    assert_eq!(Signal::SigChld.number(), 17);
    assert_eq!(Signal::SigCont.number(), 18);
    assert_eq!(Signal::SigStop.number(), 19);

    for signal in Signal::ALL {
        assert_eq!(Signal::from_number(signal.number()), Some(signal));
        assert_eq!(bit_of(signal.number()), signal.bit());
    }
}

#[test]
fn signal_bits_are_numbered_from_one() {
    assert_eq!(Signal::SigInt.bit(), 1 << 1);
    assert_eq!(Signal::SigKill.bit(), 1 << 8);
    assert_eq!(Signal::SigStop.bit(), 1 << 18);
    assert_eq!(bit_of(MIN_SIG), 1);
    assert_eq!(bit_of(MAX_SIG), 1 << 63);
    assert_eq!(bit_of(0), 0);
    assert_eq!(bit_of(MAX_SIG + 1), 0);
}

#[test]
fn kill_and_stop_are_not_catchable() {
    assert!(!Signal::SigKill.is_catchable());
    assert!(!Signal::SigStop.is_catchable());
    for signal in Signal::ALL {
        if signal != Signal::SigKill && signal != Signal::SigStop {
            assert!(signal.is_catchable(), "{signal:?} must be catchable");
        }
    }
}

#[test]
fn default_actions_follow_linux() {
    assert_eq!(Signal::SigKill.default_action(), DefaultAction::Terminate);
    assert_eq!(Signal::SigTerm.default_action(), DefaultAction::Terminate);
    assert_eq!(Signal::SigInt.default_action(), DefaultAction::Terminate);
    assert_eq!(Signal::SigPipe.default_action(), DefaultAction::Terminate);
    assert_eq!(Signal::SigChld.default_action(), DefaultAction::Ignore);
    assert_eq!(Signal::SigQuit.default_action(), DefaultAction::Core);
    assert_eq!(Signal::SigIll.default_action(), DefaultAction::Core);
    assert_eq!(Signal::SigBus.default_action(), DefaultAction::Core);
    assert_eq!(Signal::SigSegv.default_action(), DefaultAction::Core);
    assert_eq!(Signal::SigStop.default_action(), DefaultAction::Stop);
    assert_eq!(Signal::SigCont.default_action(), DefaultAction::Continue);

    assert!(Signal::SigKill.default_action().is_fatal());
    assert!(Signal::SigSegv.default_action().dumps_core());
    assert!(!Signal::SigTerm.default_action().dumps_core());
}

#[test]
fn raise_sets_a_bit_and_reports_novelty() {
    let mut set: SigSet = 0;
    assert!(raise(&mut set, Signal::SigTerm));
    assert!(is_pending(set, Signal::SigTerm));
    assert!(!raise(&mut set, Signal::SigTerm), "already pending");
    assert_eq!(set, Signal::SigTerm.bit());
}

#[test]
fn pending_and_take_follow_signal_number_order() {
    let mut set: SigSet = 0;
    raise(&mut set, Signal::SigTerm); // 15
    raise(&mut set, Signal::SigInt); // 2
    raise(&mut set, Signal::SigChld); // 17

    assert_eq!(pending(set), Some(2));
    assert_eq!(take_pending(&mut set), Some(2));
    assert_eq!(take_pending(&mut set), Some(15));
    assert_eq!(take_pending(&mut set), Some(17));
    assert_eq!(take_pending(&mut set), None);
    assert_eq!(pending(0), None);
}

#[test]
fn clear_pending_removes_one_signal() {
    let mut set = Signal::SigInt.bit() | Signal::SigTerm.bit();
    clear_pending(&mut set, Signal::SigInt);
    assert!(!is_pending(set, Signal::SigInt));
    assert!(is_pending(set, Signal::SigTerm));
}

#[test]
fn blocked_signals_are_not_deliverable() {
    let set = Signal::SigInt.bit() | Signal::SigTerm.bit();
    assert_eq!(deliverable(set, 0), Some(2));
    assert_eq!(deliverable(set, Signal::SigInt.bit()), Some(15));
    assert_eq!(deliverable(set, set), None);
}

#[test]
fn kill_and_stop_can_never_be_masked() {
    let everything = u64::MAX;
    let mask = unblockable(everything);
    assert_eq!(mask & Signal::SigKill.bit(), 0);
    assert_eq!(mask & Signal::SigStop.bit(), 0);
    assert_eq!(mask & Signal::SigTerm.bit(), Signal::SigTerm.bit());
}

#[test]
fn raise_number_validates_the_range() {
    let mut set: SigSet = 0;
    assert_eq!(raise_number(&mut set, 0), Err(Errno::Inval));
    assert_eq!(raise_number(&mut set, MAX_SIG + 1), Err(Errno::Inval));
    assert_eq!(raise_number(&mut set, 40), Ok(true));
    assert_eq!(set, 1 << 39);
    assert_eq!(raise_number(&mut set, 40), Ok(false));
}

#[test]
fn new_state_is_default_and_unblocked() {
    let state = SignalState::new();
    assert_eq!(state.blocked(), 0);
    assert!(state.is_default(Signal::SigKill));
    assert!(!state.is_ignored(Signal::SigTerm));
    assert_eq!(
        state.classify(Signal::SigTerm),
        Delivery::Default(DefaultAction::Terminate)
    );
}

#[test]
fn set_action_installs_a_handler_and_classifies_it() {
    let mut state = SignalState::new();
    let action = SignalAction {
        handler: 0x4000,
        flags: SA_RESTART,
        mask: Signal::SigKill.bit() | Signal::SigInt.bit(),
        restorer: 0x5000,
    };
    assert_eq!(state.set_action(Signal::SigTerm, action), Ok(()));

    let stored = state.action(Signal::SigTerm);
    assert_eq!(stored.handler, 0x4000);
    assert_eq!(stored.flags, SA_RESTART);
    assert_eq!(stored.restorer, 0x5000);
    assert_eq!(
        stored.mask,
        Signal::SigInt.bit(),
        "SIGKILL must be stripped from the handler mask"
    );
    assert!(!state.is_default(Signal::SigTerm));
    assert_eq!(state.classify(Signal::SigTerm), Delivery::Handler(0x4000));
}

#[test]
fn ignore_disposition_is_reported() {
    let mut state = SignalState::new();
    assert_eq!(state.set_action(Signal::SigTerm, SignalAction::IGN), Ok(()));
    assert!(state.is_ignored(Signal::SigTerm));
    assert_eq!(state.classify(Signal::SigTerm), Delivery::Ignore);
}

#[test]
fn sigkill_and_sigstop_cannot_be_caught_or_ignored() {
    let mut state = SignalState::new();
    assert_eq!(
        state.set_action(Signal::SigKill, SignalAction::IGN),
        Err(Errno::Inval)
    );
    assert_eq!(
        state.set_action(Signal::SigStop, SignalAction::IGN),
        Err(Errno::Inval)
    );
    assert_eq!(
        state.set_action(Signal::SigKill, SignalAction::DFL),
        Ok(()),
        "SIG_DFL is the only accepted disposition for SIGKILL"
    );
    assert!(state.is_default(Signal::SigKill));
}

#[test]
fn sigprocmask_supports_all_three_modes() {
    let mut state = SignalState::new();
    let int = Signal::SigInt.bit();
    let term = Signal::SigTerm.bit();

    assert_eq!(state.sigprocmask(SIG_BLOCK, int), Ok(0));
    assert!(state.is_blocked(Signal::SigInt));

    assert_eq!(state.sigprocmask(SIG_BLOCK, term), Ok(int));
    assert!(state.is_blocked(Signal::SigTerm));

    assert_eq!(state.sigprocmask(SIG_UNBLOCK, int), Ok(int | term));
    assert!(!state.is_blocked(Signal::SigInt));
    assert!(state.is_blocked(Signal::SigTerm));

    assert_eq!(state.sigprocmask(SIG_SETMASK, int), Ok(term));
    assert_eq!(state.blocked(), int);

    assert_eq!(state.sigprocmask(99, 0), Err(Errno::Inval));
}

#[test]
fn blocking_kill_or_stop_is_impossible() {
    let mut state = SignalState::new();
    assert!(!state.block(Signal::SigKill));
    assert!(!state.block(Signal::SigStop));
    assert!(!state.is_blocked(Signal::SigKill));
    assert!(!state.is_blocked(Signal::SigStop));

    let old = state.set_blocked(u64::MAX);
    assert_eq!(old, 0);
    assert_eq!(state.blocked(), unblockable(u64::MAX));

    assert!(
        !state.block(Signal::SigTerm),
        "already blocked by the full mask"
    );
    assert!(state.unblock(Signal::SigTerm));
    assert!(!state.unblock(Signal::SigTerm));
    assert!(state.block(Signal::SigTerm));
}

#[test]
fn exec_resets_handlers_but_keeps_ignored_signals_and_the_mask() {
    let mut state = SignalState::new();
    state
        .set_action(
            Signal::SigTerm,
            SignalAction {
                handler: 0x1234,
                ..SignalAction::DFL
            },
        )
        .expect("handler");
    state
        .set_action(Signal::SigChld, SignalAction::IGN)
        .expect("ignore");
    state.block(Signal::SigInt);

    state.reset_for_exec();

    assert!(state.is_default(Signal::SigTerm), "caught signals reset");
    assert!(state.is_ignored(Signal::SigChld), "ignored signals survive");
    assert!(
        state.is_blocked(Signal::SigInt),
        "the blocked mask survives"
    );
}

#[test]
fn sig_dfl_and_sig_ign_constants() {
    assert_eq!(SIG_DFL, 0);
    assert_eq!(SIG_IGN, 1);
    assert!(SignalAction::DFL.is_default());
    assert!(SignalAction::IGN.is_ignore());
    assert!(!SignalAction::IGN.is_default());
    assert!(!SignalAction::IGN.is_custom());
    assert!(SignalAction {
        handler: 0x10,
        ..SignalAction::DFL
    }
    .is_custom());
}
