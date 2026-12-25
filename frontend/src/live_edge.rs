//! Whether a message list still follows its newest message. The browser moves a
//! list by itself when messages appear or disappear above the ones being read, or
//! when the list gets another height. The scroll event for that looks like the
//! user's, and may come when more messages have already been added.

/// Where a list was when the app placed it, or found it at its newest message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub top: i32,
    /// Of all its messages.
    pub height: i32,
    /// Of the part that shows.
    pub view: i32,
}

/// Who moved a list, going by a scroll event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mover {
    /// It is where the app left it.
    App,
    /// The browser, because of a change of the layout: follow again.
    Browser,
    User,
}

/// `touched`: whether the user just used the wheel, a finger, the scroll bar or a
/// key on the list. `still`: whether the message that was the newest is where it was
/// on the screen, which it is not after the user's scrolling.
pub fn mover(
    left: Option<Place>,
    now: Place,
    following: bool,
    touched: bool,
    still: impl FnOnce() -> bool,
) -> Mover {
    match left {
        Some(left) if left.top == now.top => Mover::App,
        // Without such a change only the user moves it, also by means that no event
        // tells of, such as searching the page.
        Some(left)
            if following
                && (left.height, left.view) != (now.height, now.view)
                && (!touched || still()) =>
        {
            Mover::Browser
        }
        _ => Mover::User,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(top: i32, height: i32, view: i32) -> Place {
        Place { top, height, view }
    }

    #[test]
    fn a_following_list_is_left_only_by_the_user() {
        // 2,000 px of messages, at the newest.
        let left = Some(at(1_200, 2_000, 800));
        let alone = |now| mover(left, now, true, false, || false);
        assert_eq!(alone(at(1_200, 2_000, 800)), Mover::App);
        // A new message below does not move it.
        assert_eq!(alone(at(1_200, 2_060, 800)), Mover::App);
        // Older messages appeared above, or the oldest were dropped while new ones
        // came, or an error line above the list made it shorter.
        assert_eq!(alone(at(2_700, 3_625, 800)), Mover::Browser);
        assert_eq!(alone(at(1_100, 2_025, 800)), Mover::Browser);
        assert_eq!(alone(at(1_124, 2_037, 739)), Mover::Browser);
        // The page search found something further up.
        assert_eq!(alone(at(300, 2_000, 800)), Mover::User);
    }

    #[test]
    fn the_users_scrolling_counts_also_while_the_messages_change() {
        let left = Some(at(1_200, 2_000, 800));
        let touched = |now, still| mover(left, now, true, true, || still);
        assert_eq!(touched(at(1_100, 2_000, 800), false), Mover::User);
        assert_eq!(touched(at(1_100, 2_060, 800), false), Mover::User);
        assert_eq!(touched(at(0, 1_976, 800), false), Mover::User);
        // Touched, but moved by the browser.
        assert_eq!(touched(at(2_700, 3_500, 800), true), Mover::Browser);
    }

    #[test]
    fn a_list_being_read_is_the_users() {
        let left = Some(at(300, 2_000, 800));
        let now = at(1_800, 3_500, 800);
        assert_eq!(mover(left, now, false, false, || true), Mover::User);
        assert_eq!(mover(None, now, true, false, || true), Mover::User);
    }
}
