//! The agenda in a calendar invite's notes: invented invites in English and
//! Danish, as calendar apps hand their notes over, each with the agenda a
//! person reading it would type. The join blocks are made up after the
//! services' layouts; every link, number and code in them is invented.

use attune_agents::invite::agenda;
use attune_agents::meeting::AgendaItem;

fn topics(notes: &str) -> Vec<String> {
    agenda(notes).into_iter().map(|item| item.topic).collect()
}

/// An Outlook invite with a Teams block, as EventKit gives its notes:
/// plain text, each link in angle brackets after its words.
const TEAMS_EN: &str = "Hi all,

Let's use the hour to get the Q1 launch ready.

Agenda:
1. Welcome and goals (5 min)
2. Launch checklist review
   - pricing page
   - support rota
3. Open risks (15 min)
4. AOB

Best regards,
Mette

________________________________________________________________________________
Microsoft Teams Need help?<https://aka.ms/JoinTeamsMeeting?omkt=en-US>
Join the meeting now<https://teams.microsoft.com/l/meetup-join/19%3ameeting_EXAMPLE%40thread.v2/0>
Meeting ID: 312 845 991 027
Passcode: Xy7Kp2
________________________________

Dial in by phone
+45 32 72 66 35,,518204477#<tel:+4532726635,,518204477#> Denmark, All locations
Find a local number<https://dialin.teams.microsoft.com/example>
Phone conference ID: 518 204 477#
________________________________
For organizers: Meeting options<https://teams.microsoft.com/meetingOptions/example> | Reset dial-in PIN<https://dialin.teams.microsoft.com/usp/pstnconferencing>
________________________________________________________________________________
";

#[test]
fn a_teams_invite_gives_its_numbered_list_without_the_join_block() {
    assert_eq!(
        topics(TEAMS_EN),
        [
            "Welcome and goals",
            "Launch checklist review",
            "Open risks",
            "AOB"
        ]
    );
}

#[test]
fn the_items_are_numbered_in_order_with_nothing_making_them_done() {
    let items = agenda(TEAMS_EN);
    assert_eq!(items[0].id, "A1");
    assert_eq!(items[3].id, "A4");
    assert!(items.iter().all(|item| item.done_when.is_none()));
}

/// A Danish Outlook invite, Teams' block in Danish and the agenda as a
/// bulleted list under "Dagsorden".
const TEAMS_DA: &str = "Kære alle

Vi samler op på budgettet før bestyrelsesmødet.

Dagsorden
• Status på budget 2027
• Ansættelser i kundeservice
    o To nye stillinger
    o Opstart i januar
• Eventuelt

Med venlig hilsen
Søren

________________________________________________________________________________
Microsoft Teams-møde
Deltag på din computer, mobilapp eller rumenhed
Klik her for at deltage i mødet<https://teams.microsoft.com/l/meetup-join/19%3ameeting_EKSEMPEL%40thread.v2/0>
Møde-id: 345 678 901 234
Adgangskode: Qw9Rt3
Download Teams<https://www.microsoft.com/microsoft-teams/download-app> | Deltag på internettet<https://www.microsoft.com/microsoft-teams/join-a-meeting>
Ring ind (kun lyd)
+45 32 72 66 35,,123456789#<tel:+4532726635,,123456789#>   Denmark, All locations
Telefonkonference-id: 123 456 789#
Find et lokalt nummer<https://dialin.teams.microsoft.com/eksempel> | Nulstil PIN-kode<https://dialin.teams.microsoft.com/usp/pstnconferencing>
Få mere at vide<https://aka.ms/JoinTeamsMeeting> | Mødeindstillinger<https://teams.microsoft.com/meetingOptions/eksempel>
________________________________________________________________________________
";

#[test]
fn a_danish_teams_invite_gives_its_bullets_without_the_nested_ones() {
    assert_eq!(
        topics(TEAMS_DA),
        [
            "Status på budget 2027",
            "Ansættelser i kundeservice",
            "Eventuelt"
        ]
    );
}

/// A Zoom invitation pasted under a plain list of topics, one per line.
const ZOOM: &str = "Roadmap review
Hiring plan for the platform team
Offsite dates

Jonas Berg is inviting you to a scheduled Zoom meeting.

Topic: Q1 roadmap review
Time: Nov 18, 2026 10:00 AM Copenhagen

Join Zoom Meeting
https://us02web.zoom.us/j/81234567890?pwd=EXAMPLE

Meeting ID: 812 3456 7890
Passcode: 482915

---

One tap mobile
+4589880568,,81234567890#,,,,*482915# Denmark
+4532711227,,81234567890#,,,,*482915# Denmark

---

Dial by your location
• +45 89 88 05 68 Denmark
• +45 32 71 12 27 Denmark

Find your local number: https://us02web.zoom.us/u/kEXAMPLE
";

#[test]
fn a_zoom_invite_gives_its_plain_lines_and_drops_the_invitation() {
    assert_eq!(
        topics(ZOOM),
        [
            "Roadmap review",
            "Hiring plan for the platform team",
            "Offsite dates"
        ]
    );
}

/// A Google Calendar event, its Meet block in Danish between Google's
/// rules, the dial-in number wrapped in direction marks as Google writes
/// it, and a program with times.
const MEET_DA: &str = "Program:
09.00 Velkomst
09.15–10.00 Gennemgang af piloten (45 min)
kl. 10 Næste skridt

-::~:~::~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~::~:~::-
Deltag med Google Meet: https://meet.google.com/abc-defg-hij
Eller ring til: \u{202a}(DK) +45 78 76 84 32\u{202c} PIN-kode: \u{202a}123 456 789\u{202c}#
Flere telefonnumre: https://tel.meet/abc-defg-hij?pin=1234567890
Få flere oplysninger om Meet på: https://support.google.com/a/users/answer/9282720

Rediger ikke dette afsnit.
-::~:~::~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~::~:~::-
";

#[test]
fn a_meet_invite_gives_its_program_without_the_times() {
    assert_eq!(
        topics(MEET_DA),
        ["Velkomst", "Gennemgang af piloten", "Næste skridt"]
    );
}

/// The same block in English, under headings with a line of text each.
const MEET_HEADINGS: &str = "## Pilot results
What the three stores saw in October.

## Pricing
Agree the list price for the spring launch.

## Next steps
Who does what before the board meets.

-::~:~::~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~::~:~::-
Join with Google Meet: https://meet.google.com/abc-defg-hij
Or dial: \u{202a}(US) +1 650-555-0142\u{202c} PIN: \u{202a}987 654 321\u{202c}#
More phone numbers: https://tel.meet/abc-defg-hij?pin=9876543210
Learn more about Meet at: https://support.google.com/a/users/answer/9282720

Please do not edit this section.
-::~:~::~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~:~::~:~::-
";

#[test]
fn headings_are_the_topics_and_the_text_under_them_is_not() {
    assert_eq!(
        topics(MEET_HEADINGS),
        ["Pilot results", "Pricing", "Next steps"]
    );
}

#[test]
fn bold_lines_and_lines_ending_in_a_colon_are_headings_too() {
    let notes = "**Budget**\nThe numbers are in the shared folder.\n\nHiring:\nTwo roles are open.";
    assert_eq!(topics(notes), ["Budget", "Hiring"]);
}

#[test]
fn html_notes_are_read_as_their_text() {
    let notes = "<p>Hi team,</p><p><b>Agenda</b></p><ul><li>Q3 numbers &amp; forecast</li>\
                 <li>Churn<ul><li>by region</li></ul></li><li>Pricing (10 min)</li></ul>\
                 <p>Thanks!</p><p><a href=\"https://meet.google.com/abc-defg-hij\">Join with Google Meet</a></p>";
    assert_eq!(topics(notes), ["Q3 numbers & forecast", "Churn", "Pricing"]);
}

#[test]
fn a_list_under_the_agenda_ends_where_the_text_after_it_starts() {
    let notes = "Agenda\n- Budget\n- Hiring\n\nBackground:\nThe board asked for both.\nPlease prepare:\n- your numbers";
    assert_eq!(topics(notes), ["Budget", "Hiring"]);
}

#[test]
fn plain_lines_under_the_agenda_end_at_a_blank_line() {
    let notes = "Dagsorden:\nBudget\nAnsættelser\n\nVi ses i lokale 3.";
    assert_eq!(topics(notes), ["Budget", "Ansættelser"]);
}

#[test]
fn an_agenda_on_its_label_line_is_one_topic() {
    assert_eq!(
        topics("Agenda: sign-off on the Q4 plan"),
        ["sign-off on the Q4 plan"]
    );
}

#[test]
fn a_greeting_and_a_sign_off_are_not_topics() {
    let notes = "Hej alle,\nOpfølgning på kundemødet\nPlan for december\nMvh\nAnne";
    assert_eq!(
        topics(notes),
        ["Opfølgning på kundemødet", "Plan for december"]
    );
}

#[test]
fn a_topic_that_starts_like_a_service_line_stays() {
    let notes = "- Microsoft Teams rollout\n- Learn more about the new CRM\n- 2.5 million budget\n- 10.000 kr til kaffe";
    assert_eq!(
        topics(notes),
        [
            "Microsoft Teams rollout",
            "Learn more about the new CRM",
            "2.5 million budget",
            "10.000 kr til kaffe"
        ]
    );
}

#[test]
fn a_link_in_a_topic_is_left_out_and_the_words_stay() {
    let notes =
        "1) Review the plan https://docs.example.com/plan\n2) Decide <https://example.com/x>owners";
    assert_eq!(topics(notes), ["Review the plan", "Decide owners"]);
}

#[test]
fn notes_with_only_a_join_block_hold_no_agenda() {
    for (invite, last_word) in [
        (TEAMS_EN, "Mette"),
        (TEAMS_DA, "Søren"),
        (MEET_DA, "Næste skridt"),
        (MEET_HEADINGS, "board meets."),
    ] {
        let (_, block) = invite.split_once(last_word).unwrap_or_default();
        assert_eq!(topics(block), Vec::<String>::new(), "{block}");
    }
    assert!(agenda("").is_empty());
}

#[test]
fn a_long_invite_is_cut_to_the_agendas_limits() {
    let long_topic = "x".repeat(200);
    let mut notes = format!("- {long_topic}\n");
    for n in 0..20 {
        notes.push_str(&format!("- Item {n}\n"));
    }
    let items = agenda(&notes);
    assert_eq!(items.len(), AgendaItem::MAX_ITEMS);
    assert_eq!(items[0].topic.chars().count(), AgendaItem::MAX_TOPIC);
}
