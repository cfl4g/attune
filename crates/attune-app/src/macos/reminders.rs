//! Send to Reminders' EventKit side: one `EKEventStore`, made on the
//! `attune-reminders` thread the first time items are sent, which asks for
//! access and adds reminders, and nothing else: it never fetches, changes
//! or removes one.
//!
//! After Hex's EventKit bridge (`src/calendar.swift`,
//! anomalyco/hex@a7548271): one store, made only once access is wanted;
//! the request blocks a background thread until the person answers; and
//! a grant in this process counts even while EventKit's status still says
//! "not determined", which it can until the app relaunches. Attune sends
//! the same messages with `objc2`, as its other macOS calls do, so the
//! build compiles no second language. Hex asks for full access to
//! events; this asks for full access to reminders
//! (`requestFullAccessToRemindersWithCompletion:`, macOS 14, below the
//! bundle's minimum of 15): reminders have no add-only access.

use std::ptr;
use std::sync::mpsc;

use attune_core::export::Reminder;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::NSString;

use crate::reminders::{Access, ReminderStore};

#[link(name = "EventKit", kind = "framework")]
unsafe extern "C" {}

/// `EKEntityTypeReminder`.
const ENTITY_REMINDER: usize = 1;

/// Reminders through EventKit.
#[derive(Default)]
pub struct EventKit {
    store: Option<Retained<AnyObject>>,
    /// This process's request was granted (Hex's `grantedHere`).
    granted_here: bool,
}

impl EventKit {
    fn class() -> Result<&'static AnyClass, String> {
        AnyClass::get(c"EKEventStore").ok_or_else(|| "EventKit is not available".to_string())
    }

    /// EventKit's status for reminders: 0 not determined, 1 restricted,
    /// 2 denied, 3 full access, 4 write only (events only).
    fn status() -> Result<isize, String> {
        let class = Self::class()?;
        // SAFETY: a class method taking EKEntityType (NSUInteger) and
        // returning EKAuthorizationStatus (NSInteger).
        Ok(unsafe { msg_send![class, authorizationStatusForEntityType: ENTITY_REMINDER] })
    }

    fn store(&mut self) -> Result<&Retained<AnyObject>, String> {
        if self.store.is_none() {
            let class = Self::class()?;
            // SAFETY: `new` on EKEventStore returns a retained store.
            let store: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
            self.store = Some(store.ok_or("EventKit made no store")?);
        }
        self.store
            .as_ref()
            .ok_or_else(|| "EventKit made no store".into())
    }

    /// Shows macOS's prompt and waits for the answer: granted, or the
    /// reason the request failed.
    fn request(&mut self) -> Result<bool, String> {
        let store = self.store()?.clone();
        let (answer, answered) = mpsc::channel::<(bool, Option<String>)>();
        let handler = RcBlock::new(move |granted: Bool, error: *mut AnyObject| {
            let reason = (!error.is_null()).then(|| {
                // SAFETY: EventKit passes an NSError or nil; it is not nil
                // here, and `localizedDescription` returns an NSString.
                let text: Option<Retained<NSString>> =
                    unsafe { msg_send![error, localizedDescription] };
                text.map(|t| t.to_string()).unwrap_or_default()
            });
            // This thread waits for it; if it has gone, nobody needs it.
            answer.send((granted.as_bool(), reason)).ok();
        });
        // SAFETY: an EKEventStore method taking a `void (^)(BOOL, NSError
        // *)` completion block, which EventKit copies and calls once, on a
        // queue of its own; the block's state is a Sender, which is Send.
        unsafe {
            let _: () = msg_send![
                &*store,
                requestFullAccessToRemindersWithCompletion: &*handler
            ];
        }
        match answered.recv() {
            Ok((true, _)) => Ok(true),
            Ok((false, Some(reason))) if !reason.is_empty() => Err(reason),
            Ok((false, _)) => Ok(false),
            Err(_) => Err("macOS did not answer".into()),
        }
    }
}

impl ReminderStore for EventKit {
    fn access(&mut self) -> Access {
        let status = match Self::status() {
            Ok(status) => status,
            Err(reason) => return Access::Failed(reason),
        };
        match status {
            3 => Access::Granted,
            0 if self.granted_here => Access::Granted,
            0 => match self.request() {
                Ok(true) => {
                    self.granted_here = true;
                    Access::Granted
                }
                Ok(false) => Access::Refused,
                Err(reason) => Access::Failed(reason),
            },
            _ => Access::Refused,
        }
    }

    fn add(&mut self, reminder: &Reminder) -> Result<(), String> {
        let store = self.store()?.clone();
        autoreleasepool(|_| {
            let class = AnyClass::get(c"EKReminder").ok_or("EventKit has no reminders")?;
            // SAFETY: `reminderWithEventStore:` takes the store and returns
            // a new, autoreleased EKReminder; `defaultCalendarForNewReminders`
            // returns the list new reminders go in, or nil.
            let (item, list): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
                (
                    msg_send![class, reminderWithEventStore: &*store],
                    msg_send![&*store, defaultCalendarForNewReminders],
                )
            };
            let item = item.ok_or("EventKit made no reminder")?;
            let list = list.ok_or(
                "Reminders has no default list: choose one in Reminders, Settings, Default List",
            )?;
            let title = NSString::from_str(&reminder.title);
            let notes = NSString::from_str(&reminder.notes);
            // SAFETY: EKReminder's (EKCalendarItem's) setters take an
            // NSString title and notes and the EKCalendar it goes in.
            unsafe {
                let _: () = msg_send![&*item, setTitle: &*title];
                let _: () = msg_send![&*item, setNotes: &*notes];
                let _: () = msg_send![&*item, setCalendar: &*list];
            }
            if let Some(day) = reminder.due {
                let (year, month, date) = day.civil();
                let components = AnyClass::get(c"NSDateComponents").ok_or("no NSDateComponents")?;
                // SAFETY: `new` returns a retained NSDateComponents; its
                // setters take NSInteger; `setDueDateComponents:` takes
                // them. A date without an hour is an all-day due date.
                unsafe {
                    let due: Option<Retained<AnyObject>> = msg_send![components, new];
                    let due = due.ok_or("no date components")?;
                    let _: () = msg_send![&*due, setYear: year as isize];
                    let _: () = msg_send![&*due, setMonth: month as isize];
                    let _: () = msg_send![&*due, setDay: date as isize];
                    let _: () = msg_send![&*item, setDueDateComponents: &*due];
                }
            }
            let mut error: *mut AnyObject = ptr::null_mut();
            // SAFETY: `saveReminder:commit:error:` takes the reminder, a
            // BOOL and an `NSError **` it fills on failure, and returns
            // BOOL.
            let saved: Bool = unsafe {
                msg_send![&*store, saveReminder: &*item, commit: Bool::YES, error: &mut error]
            };
            if saved.as_bool() {
                return Ok(());
            }
            if error.is_null() {
                return Err("Reminders did not save it".into());
            }
            // SAFETY: on failure EventKit set `error` to an NSError.
            let text: Option<Retained<NSString>> =
                unsafe { msg_send![error, localizedDescription] };
            Err(text.map_or_else(|| "Reminders did not save it".into(), |t| t.to_string()))
        })
    }
}

/// The store the app sends reminders to.
pub fn open() -> Box<dyn ReminderStore> {
    Box::new(EventKit::default())
}
