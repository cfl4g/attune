//! From Calendar's EventKit side: one `EKEventStore`, made on the
//! `attune-calendar` thread the first time From Calendar is pressed, which
//! asks for access and reads the events around now, and nothing else: it
//! never adds, changes or removes an event.
//!
//! After Hex's EventKit bridge (`src/calendar.swift`,
//! anomalyco/hex@a7548271), as Send to Reminders' bridge is
//! (`reminders.rs`): one store, made only once access is wanted; the
//! request blocks a background thread until the person answers; a grant in
//! this process counts while EventKit's status still says "not
//! determined". Its own store, not Reminders': each thread keeps the store
//! it made, so no store is shared between threads.
//!
//! The access asked for is full access to events
//! (`requestFullAccessToEventsWithCompletion:`, macOS 14, the bundle's
//! `NSCalendarsFullAccessUsageDescription`), the least that reads: macOS
//! has no read-only calendar access, and write-only access
//! (`requestWriteOnlyAccessToEventsWithCompletion:`) cannot read an event.
//! Write-only access granted before asks again, for full.

use std::sync::mpsc;

use attune_core::date::Timestamp;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSArray, NSDate, NSString};

use crate::events::{Access, Event, EventStore};

#[link(name = "EventKit", kind = "framework")]
unsafe extern "C" {}

/// `EKEntityTypeEvent`.
const ENTITY_EVENT: usize = 0;
/// `EKEventStatusCanceled`.
const CANCELED: isize = 3;
/// `EKParticipantStatusDeclined`.
const DECLINED: isize = 3;

/// The calendar through EventKit.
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

    /// EventKit's status for events: 0 not determined, 1 restricted, 2
    /// denied, 3 full access, 4 write only.
    fn status() -> Result<isize, String> {
        let class = Self::class()?;
        // SAFETY: a class method taking EKEntityType (NSUInteger) and
        // returning EKAuthorizationStatus (NSInteger).
        Ok(unsafe { msg_send![class, authorizationStatusForEntityType: ENTITY_EVENT] })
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
                requestFullAccessToEventsWithCompletion: &*handler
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

impl EventStore for EventKit {
    fn access(&mut self) -> Access {
        let status = match Self::status() {
            Ok(status) => status,
            Err(reason) => return Access::Failed(reason),
        };
        match status {
            3 => Access::Granted,
            0 if self.granted_here => Access::Granted,
            0 | 4 => match self.request() {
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

    fn events(&mut self, from: Timestamp, to: Timestamp) -> Result<Vec<Event>, String> {
        let store = self.store()?.clone();
        autoreleasepool(|_| {
            let start = NSDate::dateWithTimeIntervalSince1970(from.unix() as f64);
            let end = NSDate::dateWithTimeIntervalSince1970(to.unix() as f64);
            let none: *const AnyObject = std::ptr::null();
            // SAFETY: `predicateForEventsWithStartDate:endDate:calendars:`
            // takes two NSDates and an NSArray of calendars, nil for every
            // calendar, and returns an NSPredicate; `eventsMatchingPredicate:`
            // takes it and returns an NSArray of EKEvent, the events that
            // overlap the range.
            let found: Option<Retained<NSArray<AnyObject>>> = unsafe {
                let predicate: Option<Retained<AnyObject>> = msg_send![
                    &*store,
                    predicateForEventsWithStartDate: &*start,
                    endDate: &*end,
                    calendars: none
                ];
                let predicate = predicate.ok_or("EventKit made no search")?;
                msg_send![&*store, eventsMatchingPredicate: &*predicate]
            };
            let Some(found) = found else {
                return Ok(Vec::new());
            };
            Ok(found
                .iter()
                .filter(|event| !cancelled_or_declined(event))
                .map(|event| read_event(&event))
                .collect())
        })
    }
}

fn read_event(event: &AnyObject) -> Event {
    type Read = (
        Option<Retained<NSString>>,
        Option<Retained<NSString>>,
        Option<Retained<NSDate>>,
        Option<Retained<NSDate>>,
        Bool,
    );
    // SAFETY: EKEvent's (EKCalendarItem's) `title` and `notes` return an
    // NSString or nil, `startDate` and `endDate` an NSDate, `isAllDay`
    // BOOL.
    let (title, notes, start, end, all_day): Read = unsafe {
        (
            msg_send![event, title],
            msg_send![event, notes],
            msg_send![event, startDate],
            msg_send![event, endDate],
            msg_send![event, isAllDay],
        )
    };
    let text = |s: Option<Retained<NSString>>| s.map(|s| s.to_string()).unwrap_or_default();
    let at = |date: Option<Retained<NSDate>>| {
        Timestamp::from_unix(date.map_or(0.0, |d| d.timeIntervalSince1970()).floor() as i64)
    };
    Event {
        title: text(title),
        notes: text(notes),
        start: at(start),
        end: at(end),
        all_day: all_day.as_bool(),
    }
}

/// Cancelled by its organizer, or declined by the person.
fn cancelled_or_declined(event: &AnyObject) -> bool {
    // SAFETY: `status` returns EKEventStatus (NSInteger); `attendees`
    // returns an NSArray of EKParticipant or nil.
    let (status, attendees): (isize, Option<Retained<NSArray<AnyObject>>>) =
        unsafe { (msg_send![event, status], msg_send![event, attendees]) };
    if status == CANCELED {
        return true;
    }
    attendees.is_some_and(|attendees| {
        attendees.iter().any(|person| {
            // SAFETY: EKParticipant's `isCurrentUser` returns BOOL and
            // `participantStatus` EKParticipantStatus (NSInteger).
            let (me, answer): (Bool, isize) = unsafe {
                (
                    msg_send![&*person, isCurrentUser],
                    msg_send![&*person, participantStatus],
                )
            };
            me.as_bool() && answer == DECLINED
        })
    })
}

/// The calendar From Calendar reads.
pub fn open() -> Box<dyn EventStore> {
    Box::new(EventKit::default())
}
