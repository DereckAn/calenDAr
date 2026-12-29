# calenDAr — Architecture

calenDAr turns an old TV into a wall dashboard for my day: an hour-by-hour calendar, my daily routine blocks (Rust, piano, reading, projects, gym, games), my tasks and projects, what I'm doing right now, and questions about what I'm studying, scheduled so I remember them. I plan my days in calenDAr itself, from my phone or laptop: tasks for today, this week or this month, and the AI suggests where they fit. At night it reviews the day: what I did and learned in each block, and whether I'm advancing or wasting time. Think Skylight Calendar, plus tasks, AI planning, time tracking, spaced repetition and a daily review. Syncing a Google/iCloud/Outlook calendar is optional.

> **Living document.** Change it in the same PR as the code it describes. Status of the work lives on the [Project board](https://github.com/users/DereckAn/projects/10). This file holds the design and the decisions. See [How this document is maintained](#how-this-document-is-maintained).

---

## 1. Hardware

### What I have

| | Details |
|---|---|
| **TV** | Samsung **UN55C5000** (Dec 2010). 55", 1080p, LED-backlit LCD (no real burn-in risk). Inputs: HDMI on the side panel (to confirm in #9), PC IN (VGA), component/AV, LAN. Rated up to 190 W, so it should be off when nobody's looking. |
| **Computer** | **ASUS Taichi 21** (2012). Core i5-3317U or i7-3517U, **4 GB RAM soldered**, 128–256 GB SSD, micro-HDMI, Mini-VGA, Wi-Fi + USB Ethernet adapter. |
| **TV power** | **ESP32 + IR LED** (~$10–15 in parts), powered from the laptop's USB. Acts as the TV remote for the server. |

### Options compared

| | **ASUS Taichi 21** ✅ | Raspberry Pi 5 4 GB (fallback) | Apple TV (owned) | Mini PC, Intel N150 16 GB |
|---|---|---|---|---|
| Cost | **$0**, already owned (+ ~$8 cable) | ~$160 with parts (Dec 2026 prices) | $0 + $99/yr developer account | ~$285–350 |
| Runs the server + kiosk | ✅ | ✅ | ❌ needs a native tvOS app **and** a server elsewhere | ✅ |
| Turns TV on/off (HDMI-CEC) | ❌ → ESP32 + IR | ✅ | ✅ | ❌ |
| Local LLM | ❌ (4 GB) | ❌ (4 GB) | ❌ | ✅ small models |
| Cons | Fan noise, dead battery (replacing), ~10–30 W | Cost | Second codebase in Swift | Cost |

### Decision: laptop shows the dashboard and runs the server, an ESP32 turns the TV on and off

- **Laptop:** shows the dashboard and runs the server. It stays on 24/7, so when the TV wakes up the dashboard is already there. That's what makes it "instant", not the framework.
- **ESP32 + IR LED:** turns the TV on and off when the server tells it to, and picks the laptop's HDMI input with the remote's input codes (#44–#46). Laptops have no HDMI-CEC, so infrared does the job of the remote.
- **No TV timer.** The ESP32 is the only automatic switch. Until it works, I turn the TV on and off by hand.
- **The hardware stays swappable.** The TV only shows a web page from a local server, so a Raspberry Pi or a mini PC can replace the laptop without code changes.

### Ruled out

- **Replacing the TV's firmware.** SamyGO, the Samsung TV hacking project, roots C-series models with *Internet@TV*; the C5000 is the non-smart model. Even rooted, a 2010 chip can't run a modern browser or UI. Risk of bricking the TV.
- **Apple TV.** tvOS has no browser or web view, so it would need a native Swift app plus a server somewhere else. Possible later as an extra screen.
- **Local LLM on this hardware.** 4 GB RAM. A hosted model costs cents a month for this app (#77). If I want local models later: Ollama on my Mac.

### Before relying on the laptop (#9, #10)

- **Battery:** dead. The laptop runs on AC for now; a replacement battery is on the way. Check the old one for swelling (bulging case, lifted trackpad, lid not closing flat) when taking it out. Until the new one is in, a power cut turns the laptop off: look for "power on after AC loss" in the BIOS (#9).
- **Lid closed:** Linux set to ignore the lid switch; built-in screens off, HDMI only.
- **Fan:** clean it; it runs all day.

---

## 2. System overview

```mermaid
flowchart LR
  subgraph Home["Home network / Tailscale"]
    subgraph Laptop["ASUS Taichi 21 (Debian)"]
      K["cog kiosk<br/>/tv"] -->|"fetch /tv/panels every 30 s"| S
      S["calendar (Rust binary)<br/>/tv, /admin, /api"] --> DB[(SQLite<br/>data/calendar.db)]
      J["Sync task<br/>every 5 min"] --> DB
      R["Review task<br/>DAY_REVIEW_AT"] --> DB
    end
    TV["Samsung UN55C5000"] ---|HDMI| Laptop
    S -->|"HTTP: on / off / input"| E["ESP32 + IR LED"]
    E -.->|infrared| TV
    P["Phone<br/>/admin"] -->|HTTP over Tailscale| S
  end
  J -->|ICS| Cal["Google / iCloud / Outlook calendar"]
  S -->|card generation| AI["AI API (OpenRouter)"]
  R -->|day summary| AI
```

| Piece | Job |
|---|---|
| **/tv** | Read-only display page in the kiosk, styled as a **departures board** (#71). Split-flap clock and date; a row per event and task for today (time, activity, status: IN FLIGHT, LANDED, DELAYED, BOARDING n min, NEXT n min, ON TIME, READY; up to 8 rows, landed ones make room first); a thin day strip (`DAY_START`–`DAY_END`) with two tracks: today's routine blocks in their own colors, dimmed where a calendar event takes the same time and solid while running (#38), and below it events and scheduled tasks; an IN FLIGHT box with the task I'm doing now and its elapsed timer (#25); a Routine box with the block running now and its time left, or else the next block and the time until it starts (#38); a Study box with the due card whose turn it is: the question, then its answer (#28), and how well I know its topic (#74); projects with segmented done/total bars, left out when the column is full, so the study card always has room. Long cards get smaller text, and fade out at the bottom if they still don't fit. **Evening review** (#40): from `DAY_REVIEW_AT` to midnight, once today's review exists, it replaces the board, side column and strip: today's routine blocks and tasks in two columns (status, planned vs actual, the AI's line for each) and the verdict below. Clock, date and the strip's now marker run from the laptop's clock in a small inline script; the same script fetches `/tv/panels` every 30 s and swaps each panel by `id`. Layout sized in `vh` (1em = 32 px at 1080p) inside 5% overscan margins. |
| **/admin** | Phone and laptop pages behind a PIN. Today: quick add with a horizon (Today / This week / This month / Someday), lists grouped Today / Upcoming / This week / This month / Someday, tap the circle to complete, a page per task to edit title, time, estimate, deadline, project (typed; new names create the project) and notes, or delete it (#23). **Doing now** (#25): "▶ Start now" on a task's page starts its timer (stopping whatever ran) and writes a `TIME_ENTRY`; the list shows an IN FLIGHT banner with the elapsed time and Stop; finishing the task also stops it. Plain HTML forms: post, then redirect. Styled as a **departures board** (#70): tasks are rows with a time column and a status (IN FLIGHT, BOARDING, ON TIME, DELAYED, LANDED, READY, SCHEDULED, STANDBY); the login is a PIN keypad with split-flap slots. **Routine** (#37): `/admin/routine` lists the weekly blocks by start time (color, start, end, length, days, linked project); a page per block sets name, days (Mon–Sun toggles), start, minutes, project, color and active, or deletes it. An empty routine offers the example (Reading, Gym, Projects, Rust, Piano, Games on weekdays) to adjust. Blocks that run at the same time on a day are listed in a red warning; paused blocks don't count. **Doing a block** (#39): Departures lists today's blocks (IN FLIGHT, LANDED, CANCELLED when skipped, ON TIME, BOARDING, DELAYED once over untouched); each opens `/admin/blocks/{id}` to start its timer (same one running entry as tasks; the TV's IN FLIGHT box shows it), mark it skipped today, or answer "What did you do / learn?" (one text box; dictation works). Stopping a block goes straight to that question, and Departures asks about the block that ended or stopped last until it has a note or is skipped. Landing a task from its page can carry a note too. **History** (#40): `/admin/history` lists every reviewed day (totals, REVIEWED or STATS when there's no written review); `/admin/history/{date}` shows the day's review with its notes and a Regenerate button (rebuilds the stats from what's logged now and asks the AI again); "Review today now" writes today's before `DAY_REVIEW_AT`. Installable on the phone's home screen (`/manifest.webmanifest`, public). **Plan · day** (#57): `/admin/plan/day?date=` (today by default, ‹ › to move a day, linked as Plan from Departures) draws the day as a vertical timeline, 4rem per hour from `DAY_START` to `DAY_END`, stretched to fit every item and, today, the now line: routine blocks in their own narrow lane, calendar events and scheduled tasks beside them, overlaps side by side. Tapping a task opens a panel to set its time and minutes, or take its time off ("No time" keeps it on that day); below, the day's tasks with no time yet (today also lists carried-over and overdue ones), and a form that adds a task straight onto that day, with or without a time. Calendar events show only for yesterday to tomorrow, as cached. **Plan · week / month** (#57): Day / Week / Month tabs on all three. `/admin/plan/week?date=` (any date in the week; ‹ › by week) shows the week's tasks with no day yet (this week also carries earlier weeks' leftovers) and the 7 days with their tasks, done ones struck: a list on the phone, 7 columns from 900 px. `/admin/plan/month?date=` shows the month's goals with no week yet (carrying earlier months' in the current month) and every week that touches the month with its week tasks and how many open tasks are already on its days. Each open task has a **Move…** menu (submits on change; a Move button without JavaScript): a day of the week, the week with no day, next week, or the month with no week; in the month view, a week of the month, the month with no week, or next month. Moving to another day keeps the time of day; moving to a week or month takes the time off (`tasks::move_to`). After a move the page comes back, only ever to a `/admin/plan/` page. **Plan my day** (#58): a button on the day view, today or later. the AI's suggestions show as dashed drafts on the timeline and as cards above it (time and minutes to edit, the reason, Accept, Reject); "Plan again" replaces them. It also suggests when to re-study weak topics (#74); accepting one adds the task "Re-study …" at that time. Without an API key, or when the call fails, the page says why. **Plan my week / month** (#59): the same button on those views, while they have a day or week left. Suggested days (or weeks) show as dashed entries in place and as cards with the reason, a menu to pick another day or week, Accept and Reject. **Study** (#26): `/admin/study` lists the topics with their number of cards, how many cards are due now (#27), and how well I know each topic: Learning, Weak or Mastered, with its success rate (#74); adding one by name opens its page (`/admin/study/{id}`), with a form to add a card (question, answer, optional source), its cards newest first, and the topic's name, color, active and delete. `/admin/cards/{id}` edits or deletes a card. **Cards from notes** (#30): `/admin/study/{id}/drafts` takes pasted notes (or just what to learn) and shows up to 10 cards the AI drafted, to tick, edit and save. **Review** (#29): `/admin/review` shows the card that's on the TV, its answer (open once the TV shows it, or on a tap) and four buttons: Again, Hard, Good, Easy. After Again it offers **Explain + more questions** (#73): a short explanation of the missed card and 2 or 3 new questions on the same idea, to tick, edit and save. |
| **/login, /logout** | PIN form → signed session cookie (30 days); logout clears it (#22). |
| **/api** | `/api/health` (checks the DB). Data-changing routes live under `/admin` behind the PIN. |
| **Sync task** | Background tokio task. Fetches ICS calendars every 5 min into SQLite, so the TV keeps working when the internet is down. |
| **Review task** | Every minute from `DAY_REVIEW_AT` to midnight: if today has no review yet, builds the day's stats and asks the AI for the end-of-day review. Stored in `DAILY_REVIEW`. Restarting the server doesn't write a second one (#40). |
| **SQLite** | Single file database on the laptop. Backed up nightly (#16). |
| **cage + cog** | Shows `/tv` full screen on boot. Nothing else on screen. |
| **TV power task** | At `TV_ON` / `TV_OFF` tells the ESP32 to power the TV on (then switch to `TV_INPUT`) or off. /admin has manual buttons. |
| **ESP32 + IR LED** | Rust firmware with a tiny HTTP API (`/tv/on`, `/tv/off`, `/tv/input/{n}`). Sends the Samsung remote's IR codes. |
| **Tailscale** | Reach the laptop from the phone/Mac anywhere, without opening router ports. |

---

## 3. Stack

| Layer | Choice | Why |
|---|---|---|
| Language | **Rust** | One small, fast binary that fits easily in 4 GB. It's what I'm studying, so the project is practice too. |
| Server | **tokio + axum** | Serves the TV page, the phone pages and the API from one process. Runs background tasks (sync, review). |
| Pages | **askama** templates + plain CSS + a little plain JS | Server-rendered HTML, no frontend framework, no build step, no JS library. The TV's refresh is `fetch()` + swap by `id`. |
| DB | **SQLite** via **sqlx** | One user, one box: no database server. Migrations run at startup. A single file is easy to back up. |
| HTTP client | **reqwest** (rustls TLS) | Calendar feeds and the AI API. No OpenSSL to install on the laptop. |
| Calendar | **ICS feeds** via the `icalendar` crate (parser + recurrence, built on `rrule`) and `chrono-tz` | Works with Google, iCloud and Outlook through a private URL. No OAuth. Read-only, which is all the TV needs. |
| Spaced repetition | **rs-fsrs** 1.2 | FSRS, the modern scheduler used by Anki. Don't write our own. |
| AI: planning, question generation, day review | **DeepSeek V4.1 Flash on OpenRouter** over `reqwest` | OpenAI-style chat completions with a strict JSON schema (`response_format`), so any compatible API works by changing the URL and model (Kimi, a local Ollama). On OpenRouter only hosts that enforce the schema and don't keep or train on the data. Claude's Messages API still works with an Anthropic key. |
| Tests | `cargo test` | Built in. |
| Display | Debian 13 + **cage** (one-app Wayland compositor) + **cog** (WPE WebKit kiosk browser) | Much lighter than a desktop + Chromium. Chromium in cage is the fallback. |
| TV power | **ESP32** firmware in Rust (esp-rs: `esp-idf-svc`, RMT peripheral for IR), flashed with `espflash` | Infrared works on any TV, no HDMI-CEC needed. Same language as the server. |
| Ops | systemd, Tailscale, GitHub Actions builds the binary, `deploy.sh` copies it | Nothing compiles on the laptop. No Docker. |

**Updating the TV:** the page fetches `/tv/panels` every 30 s and swaps in fresh HTML. A failed request keeps the old content. Switch to Server-Sent Events only if 30 s ever feels slow (e.g. for remote-control reactions, #31).

**Considered, not used now:** GPUI (needs Vulkan; the Taichi's Intel HD 4000 only has incomplete Vulkan 1.0 support on Linux), Tauri (could wrap the same pages later), Next.js (too heavy for 4 GB).

---

## 4. Code layout

**Today:** `src/main.rs` has env config, app state, SQLite connect + migrations, routes (`/tv`, `/login`, `/admin`, `/api/health`, static files) and a router test. `src/tv.rs` has the TV page: the board rows and their statuses, the day strip's hour range (`DAY_START` / `DAY_END`) and block layout (positions, stacked lanes for overlaps), the project bars, and today's routine blocks and the one now or next (#38). `src/calendar.rs` has the ICS sync: fetch, parse + expand, store, and today's query. `src/auth.rs` has the admin PIN: constant-time PIN check, HMAC-signed session cookie, wrong-PIN limit and the guard on everything under `/admin`. `src/admin.rs` has the admin pages and their form validation; `src/routine_admin.rs` the routine pages under `/admin/routine` and today's block pages under `/admin/blocks` with their form validation. `src/tasks.rs` has the task model and its queries: today, upcoming, by horizon, project progress, doing now / start / stop (one running time entry), create, edit (finds or creates the project), toggle done, delete. `src/routine.rs` has routine blocks: list, create, edit, delete, the example routine, overlap warnings (#37), blocks for a weekday and their times on a date (#36), start, skip, notes and each block's day (timer, notes, skip, status) (#39). `src/review.rs` has the end-of-day review (#40): the day's stats, the prompt and the check of Claude's answer, storing and reading `daily_reviews`, and the background task; `src/review_admin.rs` the history pages under `/admin/history`. `src/planner.rs` has "Plan my day" (#58) and "Plan my week / month" (#59): what Claude gets, the check of every suggestion, and the drafts. `src/study.rs` has the study topics and cards (#26), `src/card_drafts.rs` the cards the AI drafts from notes (#30) and after a miss (#73), `src/mastery.rs` how well I know each topic (#74), `src/srs.rs` which cards to ask now and when a rated card comes back (#27), `src/study_admin.rs` their pages under `/admin/study` and `/admin/cards` with their form validation. `src/backup.rs` makes the nightly database copy (#16). `src/ai.rs` sends one AI request with a JSON schema and returns the parsed JSON (#77). `AI_API_KEY` picks chat completions at `AI_BASE_URL`; otherwise `ANTHROPIC_API_KEY` picks the Messages API (`output_config.format`; on the Opus 5.5 / Opus 5 / Fable models with server-side refusal fallbacks). `migrations/0001_events.sql` creates the `events` cache, `0002_tasks.sql` projects, tasks and time entries, `0003_routine.sql` routine blocks, daily notes, daily reviews and `block_id` on time entries, `0004_block_skips.sql` skipped blocks, `0005_plan_drafts.sql` suggested times, `0006_move_drafts.sql` suggested days and weeks, `0007_study.sql` topics, cards and the review log, `0008_card_followups.sql` the link from a follow-up question to the missed card, `0009_study_drafts.sql` suggested re-study times; `tests/fixtures/sample.ics` is the test calendar. The TV's data panels are askama macros in `templates/tv_parts.html`, rendered by the full page (`tv.html`) and by the `/tv/panels` fragment (`tv_panels.html`). Templates and CSS are compiled into the binary (askama, `include_str!`), so the deploy is a single file.

**Planned:** split `main.rs` into modules as features land:

```
Cargo.toml
src/
  main.rs            # config, migrations, start server + background tasks
  db.rs              # sqlx pool + queries
  tv.rs              # /tv page and /tv/panels: board rows, day strip, projects
  admin.rs           # phone/laptop pages + write routes (behind auth.rs)
  backup.rs          # nightly database copy, keeps 14
  auth.rs            # PIN login, session cookie, /admin guard
  calendar.rs        # ICS fetch, parse + expand, store, today's events
  routine.rs         # weekly routine blocks, overlaps, today's blocks
  routine_admin.rs   # /admin/routine pages (behind auth.rs)
  review_admin.rs    # /admin/history pages (behind auth.rs)
  study.rs           # study topics and cards
  card_drafts.rs     # AI drafts of cards, from notes and after a miss
  study_admin.rs     # /admin/study and /admin/cards pages (behind auth.rs)
  srs.rs             # rs-fsrs wrapper, due queue
  mastery.rs         # topic standing: learning, weak, mastered
  review.rs          # end-of-day stats + summary, background task
  planner.rs         # AI day/week/month suggestions + their checks
  ai.rs              # AI requests via reqwest: chat completions or Claude's Messages API
  tv_power.rs        # TV on/off schedule, calls the ESP32
firmware/            # ESP32 IR blaster (separate Cargo project, esp-rs)
templates/           # askama HTML: base, tv (+ tv_parts, tv_panels), login, admin, task_edit
static/              # app.css, icon.svg, manifest.webmanifest (all embedded)
migrations/          # sqlx SQL migrations, embedded and run at startup
deploy/
  calendar.service     # systemd unit for the server
  kiosk.service      # cage + cog on boot
scripts/deploy.sh    # ship the CI binary to the laptop
data/                # SQLite file + backups (gitignored)
```

---

## 5. Data model

Built so far: `EVENT` (#18), `PROJECT`, `TASK`, `TIME_ENTRY` (#21), `ROUTINE_BLOCK`, `DAILY_NOTE`, `DAILY_REVIEW` and `TIME_ENTRY.block_id` (#36), `BLOCK_SKIP` (#39), `PLAN_DRAFT` (#58), `MOVE_DRAFT` (#59), `TOPIC`, `CARD`, `REVIEW_LOG` (#26), `STUDY_DRAFT` (#74). Times are Unix seconds (`int`); dates are local `YYYY-MM-DD` text.

```mermaid
erDiagram
  PROJECT ||--o{ TASK : has
  TASK ||--o{ TIME_ENTRY : logs
  TASK ||--o| PLAN_DRAFT : "suggested time"
  TOPIC ||--o| STUDY_DRAFT : "suggested re-study"
  TASK ||--o| MOVE_DRAFT : "suggested day or week"
  TOPIC ||--o{ CARD : has
  CARD ||--o{ REVIEW_LOG : has
  PROJECT |o--o{ ROUTINE_BLOCK : "worked on in"
  TOPIC |o--o{ ROUTINE_BLOCK : "studied in"
  ROUTINE_BLOCK ||--o{ TIME_ENTRY : logs
  ROUTINE_BLOCK ||--o{ DAILY_NOTE : "notes on"
  TASK ||--o{ DAILY_NOTE : "notes on"
  ROUTINE_BLOCK ||--o{ BLOCK_SKIP : "skipped on"
  ROUTINE_BLOCK {
    int id
    text name
    text color
    text weekdays
    text start_time
    int duration_min
    int project_id
    int topic_id
    bool active
  }
  DAILY_NOTE {
    int id
    date date
    int block_id
    int task_id
    text text
    datetime created_at
  }
  BLOCK_SKIP {
    date date
    int block_id
    datetime created_at
  }
  DAILY_REVIEW {
    date date
    text stats_json
    text summary_text
    datetime generated_at
  }
  PROJECT {
    int id
    text name
    text color
    text status
    int created_at
  }
  TASK {
    int id
    int project_id
    text title
    text notes
    text due_date
    int scheduled_start
    int duration_min
    text horizon
    text horizon_date
    text status
    int done_at
    int created_at
  }
  TIME_ENTRY {
    int id
    int task_id
    int block_id
    datetime started_at
    datetime ended_at
  }
  TOPIC {
    int id
    text name
    text color
    bool active
    int created_at
  }
  CARD {
    int id
    int topic_id
    text question
    text answer
    text source
    int due
    int state
    float stability
    float difficulty
    int scheduled_days
    int reps
    int lapses
    int last_review
    int created_at
    int followup_of
  }
  REVIEW_LOG {
    int id
    int card_id
    int rating
    int reviewed_at
  }
  MOVE_DRAFT {
    int task_id
    text horizon
    date date
    text reason
  }
  STUDY_DRAFT {
    int topic_id
    date date
    int start_at
    int duration_min
    text reason
  }
  PLAN_DRAFT {
    int task_id
    date date
    int start_at
    int duration_min
    text reason
  }
  EVENT {
    int calendar
    text uid
    text title
    int start_at
    int end_at
    bool all_day
  }
```

- `TASK.status`: `todo` | `doing` | `done`. The database enforces: `done` ⇔ `done_at` is set; `someday` ⇔ no `horizon_date`; at most one task `doing`; at most one running `TIME_ENTRY` (partial unique indexes). Deleting a task deletes its time entries.
- **Today's tasks** (`tasks::today`): open tasks planned for that day or carried over from earlier days, open tasks due that day or earlier, tasks scheduled within the day (appointments, done or not) and tasks finished that day. Scheduled ones first by time, then by deadline. `Task::is_overdue` marks carried-over and past-deadline ones.
- `TASK.horizon`: `today` | `week` | `month` | `someday`; `horizon_date` is that day, or the week's / month's first day. `duration_min` is the estimate, and the length once scheduled.
- One-off appointments ("Dentist 16:00") are tasks with a `scheduled_start`: no separate table for my own events. Giving a task a time pins it to that day (`horizon = today`, `horizon_date` = that day); otherwise saving snaps `horizon_date` to the day, the week's Monday or the month's first day.
- "Doing now" = the one `TIME_ENTRY` with no `ended_at`. It belongs to a task **or** a routine block: the database enforces exactly one of `task_id` / `block_id`. Deleting a block deletes its time entries.
- `ROUTINE_BLOCK` is a weekly template: fixed start time (local `HH:MM`) and duration on chosen weekdays (`weekdays` like `mon,tue,wed`; the database checks both formats). Today's blocks are computed from it, not stored per day (`routine::for_weekday`: active blocks for that weekday, by start time; `Block::times_on` gives a date's start and end). A block can link to one project (several "Projects" blocks are fine) or one study topic, not both. `topic_id` is unused so far: no page sets it, and it has no foreign key. Turn a block off with `active` rather than deleting it, so its history stays. Overlaps are allowed but warned about on `/admin/routine` (`routine::overlaps`; a block past midnight counts on the next day).
- `DAILY_NOTE` is what I write after a block or task: what I did / learned (text can't be empty). Notes stay when their block or task is deleted. Skipped blocks have no time entry; a `BLOCK_SKIP` row (date, block) records the skip, and starting the block that day removes it.
- `DAILY_REVIEW` is one row per day (`date` is the key): the stats used (`stats_json`, checked to be valid JSON: blocks with planned/actual minutes, skipped and notes; tasks done, timed or planned that day with estimate, actual minutes and notes; study cards rated Again that day with the follow-up questions saved for them, #73; the weak topics, #74) and the AI's summary (`summary_text`: the JSON answer, one line per item and the verdict, or a plain note on why there is none: no API key, an API error, nothing logged). Regenerating overwrites it.
- `PLAN_DRAFT` is a time the AI suggested for a task on `date` (#58), at most one per task. It changes nothing on the task until I accept it. Setting the task's time or rejecting removes it; planning the day again replaces that day's drafts. Drafts of tasks finished, moved or scheduled in the meantime aren't shown.
- `STUDY_DRAFT` is a time the AI suggested to re-study a weak topic on `date` (#74), at most one per topic. Accepting creates a scheduled task "Re-study <topic>" with the reason as its notes; rejecting removes it; planning the day again replaces it. It shows only while the topic is weak and has no such task open or on that day.
- **Topic standing** (`mastery::standings`, #74) is worked out on the fly from `REVIEW_LOG` and the cards, never stored. *Weak*: 3 or more different cards missed in 7 days, or a success rate under 80% over 14 days with at least 2 cards missed (one card alone is left to FSRS). *Mastered*: every card at an interval of 21 days or more, and a success rate of at least 90% if there were ratings. Otherwise *learning*. The thresholds are constants at the top of `src/mastery.rs`.
- `MOVE_DRAFT` is a day (`horizon = today`) or a week (`horizon = week`, `date` = its Monday) the AI suggested for a task (#59), at most one per task. Moving the task or rejecting removes it; planning again replaces the drafts of the tasks still waiting. It shows only while its task waits in that week or month and its day or week isn't over.
- `EVENT` is a cache of the ICS feeds (#18), one row per occurrence. `calendar` is the feed's position in `CALENDAR_ICS_URLS`; `start_at` / `end_at` are Unix seconds; all-day events run from local midnight to local midnight. Rebuilt on each sync, never edited by hand.
- `TOPIC` groups cards. Pause it with `active` to keep its cards; deleting it deletes its cards and their reviews.
- `CARD` is one question and answer. A new card is due at once. `state` (0 new, 1 learning, 2 review, 3 relearning), `stability`, `difficulty`, `scheduled_days`, `reps`, `lapses` and `last_review` are the fields of `rs_fsrs::Card`, less `elapsed_days`, which the crate works out from `last_review`. The database enforces: new ⇔ never reviewed. Editing a card's text keeps its schedule. `followup_of` is the missed card a follow-up question came from (#73), set to nothing when that card is deleted.
- `REVIEW_LOG` is one row per rating: 1 again, 2 hard, 3 good, 4 easy. Written by `srs::rate` (#27) with the card's new schedule, in one transaction; a card that isn't due can't be rated, so a double tap counts once.
- **Due queue** (`srs::queue`, #27): cards of active topics that are due, longest overdue first, then new cards, oldest first. New cards stop at `STUDY_NEW_PER_DAY` a day, counting the ones first rated since local midnight. FSRS runs on its default settings: 90% expected recall, steps of minutes for a card still being learned, no random spread of dates.

---

## 6. Key flows

**TV refresh.** Kiosk loads `/tv` → every 30 s, and whenever a BOARDING / NEXT countdown reaches zero, the page fetches `/tv/panels`: one HTML fragment with every data panel (board rows, day strip blocks, all-day chips, doing now, routine, study card, projects), each with an `id`. Each element replaces the one with the same `id`; no page reload. If a request fails, the old panels stay and a "stale since hh:mm" badge appears until the next success. At 03:30 the page reloads fully to clear memory, but only after `/api/health` answers, so a down server never leaves the TV on an error page.

**Night** (#32). The page itself dims from `TV_DIM_FROM` to `TV_DIM_TO` and goes black from `TV_OFF` to `TV_ON`, by the laptop's clock, so it also works with the server down. The black page is the backup for when the ESP32 can't turn the TV off: the backlight may stay on. A key or a tap shows it for 5 minutes. All day, everything moves by up to 4 px every 5 minutes against image retention.

**Now / Next.** The server picks, among today's timed items: *now* = the running one that ends soonest (running = from start up to, not including, end); *next* = the earliest one starting later (`now_next` in `src/tv.rs`, tested with a fake clock). The page counts down to those timestamps every second, with a progress bar for *now*, and shows free time until the next item. When a countdown hits zero the page refreshes its panels (see TV refresh) so the server picks again. Today the items are calendar events; scheduled tasks and routine blocks join them in M2. Routine blocks have their own box (`routine_today` in `src/tv.rs`): the running block that ends soonest, else the next one today.

**Calendar sync.** At startup and every 5 min: fetch each `CALENDAR_ICS_URLS` entry → expand recurring events (RRULE, EXDATE, moved/cancelled occurrences via RECURRENCE-ID) for yesterday through tomorrow → replace that feed's rows in `EVENT` in one transaction. A failed fetch keeps the old rows. Unknown time zones (e.g. Outlook's Windows names) and floating times are read as the laptop's local time. Feed URLs are secrets: never logged. The TV page draws today's rows; it picks up new ones when it refreshes (#20).

**Routine block.** Today's blocks come from `ROUTINE_BLOCK` for this weekday and are drawn on the timeline beside calendar events → I tap Start on the phone (opens a `TIME_ENTRY`) → TV shows it as "doing now" with a timer → I stop it, or its time ends → the phone asks "What did you do / learn?" → `DAILY_NOTE`.

**End-of-day review.** At `DAY_REVIEW_AT` the review task collects, per block and task: planned vs actual minutes, skipped blocks, notes, tasks done, the study cards missed with the follow-ups saved for them (#73), and the weak topics, for which the verdict suggests a re-study session tomorrow (#74) → sends that to the AI → gets one line per block and task plus an honest overall verdict (advancing or wasting time) → `DAILY_REVIEW` → TV shows it for the rest of the evening, `/admin/history` keeps every day. With no API key it still shows the stats.

**Study review.** Cards rotate all day, also during calendar events and routine blocks (the evening review takes the whole board). The server picks the card (`srs::Rotation`, kept in memory, so every screen shows the same one and a restart starts over at the top of the due queue) → TV shows the question → the page reveals the answer after `STUDY_REVEAL_SEC` → after `STUDY_ROTATE_MIN` the next card in the queue takes its place; a card that is rated, deleted or paused makes room at once → I rate it on the phone at `/admin/review` (#29) → rs-fsrs computes the next due date → `REVIEW_LOG` row → TV moves on: every 3 s it asks `/tv/study` for the id of the card that should be on, and refreshes its panels when that changed.

**After a miss** (#73). I rate a card Again (FSRS brings it back soon either way) → the review page offers "Explain + more questions" → server sends the AI the card, its topic and the topic's last 100 questions → the AI returns a short explanation and 2 or 3 drafts → I tick, edit and save them like drafts from notes → they join the topic as new cards linked by `followup_of` → the evening review lists the miss and its follow-ups. No key or an API error: the page says why, and the rating stays.

**AI day plan** (#58). "Plan my day" → server sends the AI the day's open tasks without a time (today also overdue and carried-over ones, even if their old time was on an earlier day) with estimate, deadline and project, the fixed items (routine blocks not skipped, scheduled tasks, calendar events), the day range and the current time → the AI returns suggestions as structured JSON (task, start, length, reason) → server drops any for an unknown or repeated task, that overlap a fixed item or an earlier suggestion, fall outside `DAY_START`–`DAY_END` or start in the past → the rest are stored as `PLAN_DRAFT` and shown on the day view → I accept, edit or reject each → only accepted ones set `scheduled_start`, so the TV shows them. A scheduled task with no length counts as 30 min. When I edit a draft the time is mine: overlaps are allowed. 

**Re-studying a weak topic** (#74). I keep missing cards of a topic → it shows as Weak on the phone and the TV → the evening review names it and says what to re-read → "Plan my day" gives the AI each weak topic among the tasks, with its missed cards and their sources → its suggestions pass the same checks and wait as `STUDY_DRAFT` → accepting one adds a task. This goes on until the topic recovers.

**AI week and month plan** (#59). "Plan my week" takes the week's tasks with no day yet and "Plan my month" the month's goals with no week yet (the current ones also carry earlier leftovers) → server works out the free minutes of each day or week that isn't over: `DAY_START`–`DAY_END` (today from now) minus fixed items, counted once where they overlap, and minus the estimates of tasks already there (30 min without one) → the AI gives each task one of those days or weeks → server drops unknown or repeated tasks, days or weeks it didn't offer, ones without room left, and ones after the deadline when an earlier one would make it → the rest are stored as `MOVE_DRAFT` → accepting moves the task (`tasks::move_to`), to the suggested place or another. Calendar events count only from yesterday to tomorrow, as cached, so later days can look emptier than they are.

**Card generation** (#30). Paste notes on a topic's "Cards from notes" page → server sends the AI the topic's name, the notes and the topic's last 100 questions → the AI returns up to 10 question/answer drafts as structured JSON → server drops empty ones and repeated questions → I tick the ones to keep and edit them → one Save stores the ticked cards. The drafts live only on that page. No key or an API error: the page says why and keeps the notes.

---

## 7. Configuration

All settings come from environment variables: `/etc/calendar.env` on the laptop (systemd `EnvironmentFile`), `.env` for local runs (loaded at startup when it exists; variables already set win), and `.env.example` in the repo lists them all.

| Variable | Example | Used by |
|---|---|---|
| `LISTEN_ADDR` | `0.0.0.0:8080` | server |
| `DATABASE_URL` | `sqlite://data/calendar.db` | server |
| `BACKUP_DIR` | `backups` next to the database | Nightly backups (#16). Point it at a synced folder so they leave this disk |
| `TZ` | `America/Mexico_City` | everything time-related |
| `CALENDAR_ICS_URLS` | `https://…/basic.ics,https://…` | calendar sync |
| `DAY_START` / `DAY_END` | `06:00` / `23:00` | day strip range |
| `ADMIN_PIN` | — | `/admin` login; empty = admin off; at least 4 characters |
| `SESSION_SECRET` | — | signs the admin cookie; at least 32 characters (`openssl rand -hex 32`); the server won't start with a shorter one; changing it logs everyone out |
| `AI_API_KEY` | — | AI planner, card generation, day review (server only): a key for the API at `AI_BASE_URL`. No AI key at all = AI off |
| `AI_BASE_URL` | `https://openrouter.ai/api/v1` | Any OpenAI-compatible API with JSON schema support |
| `AI_MODEL` | `deepseek/deepseek-v4.1-flash-1214` | Model name as that API spells it |
| `AI_PRIVATE_HOSTS_ONLY` | `true` | OpenRouter only: hosts that don't keep or train on the data. `false` allows the others, which free models need |
| `ANTHROPIC_API_KEY` | — | Claude directly, used when `AI_API_KEY` is empty |
| `ANTHROPIC_MODEL` | `claude-opus-5-5` | Model for `ANTHROPIC_API_KEY` |
| `DAY_REVIEW_AT` | `22:00` | end-of-day review |
| `STUDY_ROTATE_MIN` / `STUDY_REVEAL_SEC` / `STUDY_NEW_PER_DAY` | `10` / `20` / `10` | study card on the TV: minutes per card, seconds until the answer (must be shorter), new cards a day |
| `TV_IR_URL` | `http://calendar-ir.local` | TV power task |
| `TV_IR_TOKEN` | — | TV power task (shared with the ESP32) |
| `TV_ON` / `TV_OFF` | `06:30` / `23:00` | TV power task; the TV page is black outside these hours (#32). Same time twice = never black |
| `TV_DIM_FROM` / `TV_DIM_TO` | `21:00` / `07:00` | TV page at half brightness (#32). Same time twice = never |
| `TV_INPUT` | `2` | HDMI input the laptop is on |

The ESP32's Wi-Fi credentials and token live in a config file in `firmware/` that isn't committed. Secrets never go in the repo or in any `/tv` response.

---

## 8. Deployment and operations

- **Server:** systemd unit runs `/opt/calendar/calendar` on port 8080, restarts on failure. Migrations run at startup.
- **Display:** systemd starts `cage -- cog http://localhost:8080/tv` on boot. Cursor hidden, screen blanking off.
- **TV power:** the server's TV power task tells the ESP32 to send IR codes (on → laptop input, off). No TV-timer fallback; by hand until the ESP32 works. The laptop stays on 24/7.
- **ESP32:** firmware built and flashed from the Mac with `espflash`. Powered from the laptop's USB, placed with a clear line of sight to the TV's IR sensor.
- **Build:** GitHub Actions runs fmt, clippy and tests on every PR and builds the release binary on main. Nothing compiles on the laptop.
- **Deploy:** `./scripts/deploy.sh` → download the latest main binary → copy over Tailscale → back up the DB → swap the binary → restart. The previous binary stays for rollback.
- **Backups** (#16): once a day from 03:00 (or at the next start, if the machine was off) the server writes a complete copy to `BACKUP_DIR` as `calendar-YYYY-MM-DD.db`, named after the database file, and keeps the last 14. A failure is logged as `backup failed: …` and tried again every 10 minutes. To survive a dead disk, `BACKUP_DIR` has to be a folder that's synced somewhere else; setting that up on the laptop waits for #15.
- **Restore,** also on a fresh machine:
  1. Stop the server.
  2. Keep the current files, if there are any: `mv data/calendar.db data/calendar-broken.db`, and the same for `data/calendar.db-journal` if it exists. A leftover journal would damage the restored file.
  3. Copy the backup into place: `cp <BACKUP_DIR>/calendar-YYYY-MM-DD.db data/calendar.db`.
  4. Start the server. It runs any newer migrations on the restored file.
  5. Check that the tasks are there. Settings and keys (`.env`, `/etc/calendar.env`) aren't in the backup: set them again.
- **Laptop care:** lid-closed operation, battery replaced, fan kept clean.
- **Security:** the laptop is only reachable on the LAN and Tailscale. `/tv`, `/tv/panels`, `/tv/study` (a card id) and `/api/health` are read-only and open; everything under `/admin` needs the PIN session: pages redirect to `/login`, anything else gets 401. The cookie is HttpOnly and SameSite=Strict (no cross-site posts). 5 wrong PINs in 15 min lock the login for the rest of that window.

---

## 9. Roadmap

Milestones are phases. Each epic is a parent issue with sub-issues. Live status: [Project board](https://github.com/users/DereckAn/projects/10).

| Milestone | Outcome | Epics |
|---|---|---|
| **M0 · Foundations** | TV shows the page from the laptop on its own schedule. Repo, CI and deploy work. | [#3 TV + kiosk laptop](https://github.com/DereckAn/calenDAr/issues/3), [#4 App skeleton, CI, deploy](https://github.com/DereckAn/calenDAr/issues/4), [#2 This document](https://github.com/DereckAn/calenDAr/issues/2), [#42 Rust + Taichi switch](https://github.com/DereckAn/calenDAr/issues/42) |
| **M1 · Day view MVP** | Clock, hour-by-hour timeline from my calendar, now/next. | [#5 TV day view](https://github.com/DereckAn/calenDAr/issues/5) |
| **M2 · Tasks, routine, planning & daily review** | Tasks from my phone or laptop, projects, "doing now" timer, backups, weekly routine blocks, day/week/month planning with AI suggestions, notes on what I did, end-of-day review. | [#6 Tasks and projects](https://github.com/DereckAn/calenDAr/issues/6), [#35 Routine blocks and daily review](https://github.com/DereckAn/calenDAr/issues/35), [#34 Design update](https://github.com/DereckAn/calenDAr/issues/34), [#56 Plan my days with AI](https://github.com/DereckAn/calenDAr/issues/56), [#55 Planner design](https://github.com/DereckAn/calenDAr/issues/55) |
| **M3 · Study & recall** | Spaced-repetition questions on the TV, generated from my notes. | [#7 Study questions](https://github.com/DereckAn/calenDAr/issues/7) |
| **M4 · Polish** | Night mode, ESP32 turns the TV on/off. | [#8 Remote and polish](https://github.com/DereckAn/calenDAr/issues/8), ESP32 issues #44–#46 under [#3 TV + kiosk laptop](https://github.com/DereckAn/calenDAr/issues/3) |

**Suggested order:** #9 (check TV + laptop, get the cable) → #13 → #14 → #17 → #18 on the Mac → #10 → #11 → #15 → rest of M1 → M2 → M3 → M4. The ESP32 (#44 → #45 → #46) can move earlier any time; until then the TV is switched by hand.

---

## 10. Decisions log

Newest first. One line per decision, plus the issue/PR where it was made. Never delete entries: add a new one that supersedes the old.

| Date | Decision | Why | Ref |
|---|---|---|---|
| 2026-12-28 | No remote control for the app: I rate cards from the phone only | The phone page does the job; no extra device, and `/tv` stays read-only without a PIN | #31 |
| 2026-12-28 | Card drafts live only on the page until saved, not in a table like suggested times (#58) | One form saves all ticked cards at once, so no reload in between can lose the rest; drafting again costs a fraction of a cent | #30 |
| 2026-12-28 | A card's FSRS state is stored in columns, not one JSON text field | The due queue (#27) and "mastered" check (#74) can filter on them in SQL, and the database can check them | #26 |
| 2026-12-27 | The server makes the nightly backup itself with `VACUUM INTO`, not a `sqlite3 .backup` cron job or timer | Nothing to install or schedule, works on the Mac too, and catches up when the machine was off at night | #16 |
| 2026-12-27 | AI runs on DeepSeek V4.1 Flash through OpenRouter by default, only on hosts that don't keep or train on the data; Claude stays as an option. Supersedes "use the Claude API" (#42) | Cents a month, open weights, many hosts; the same request works for other providers. Free tiers may use my calendar and notes | #77 |
| 2026-12-22 | Suggested times are stored in a `plan_drafts` table until settled, not only on the page | Accepting one of several with a plain form reloads the page; the rest must survive that, a restart, and moving between phone and laptop | #58 |
| 2026-12-22 | Week and month plans move tasks with a "Move…" menu, not drag and drop | Works the same on the phone and the laptop, with plain forms and no JS library; one pick, one tap | #57 |
| 2026-12-07 | Look: "Departure board" (amber on black, monospace, square corners), picked from three explored directions (paper planner, departure board, color blocks) | Dark suits a TV that's on all evening; the "what's next" board reads from the couch; most personality. Phone pages first (#70), TV next (#71) | #70 |
| 2026-12-07 | Fonts: JetBrains Mono and Space Grotesk when installed on the device, system mono / sans otherwise; nothing downloaded at runtime | The TV must work offline and nothing should call out to a font CDN; on the laptop `apt install fonts-jetbrains-mono` | #70 |
| 2026-12-07 | Admin pages are plain HTML forms (post, then redirect), no htmx | Every action is one tap and a page reload is instant on the LAN; settles the "revisit for #23" note | #23 |
| 2026-12-07 | Projects are typed by name on the task (suggestions from existing ones); a new name creates the project | No separate project screen needed to start; matching ignores case | #23 |
| 2026-12-06 | Admin login: one PIN, stateless HMAC-signed cookie (expiry + signature), HttpOnly + SameSite=Strict, not `Secure` | One user; nothing to store server-side; plain HTTP on LAN/Tailscale (Tailscale encrypts), so `Secure` would block the cookie | #22 |
| 2026-12-06 | Wrong-PIN limit is global (5 per 15 min), not per IP | Single user on a private network; someone guessing can only lock me out for 15 min. Per-IP if that ever matters | #22 |
| 2026-12-06 | Data rules live in the database: CHECKs plus partial unique indexes for "one task doing" and "one running time entry" | Holds no matter which page or job writes; a bug can't create two "doing now" | #21 |
| 2026-12-06 | No htmx (supersedes the htmx part of the #42 stack row): the TV refreshes with `fetch()` + swap by `id` | The only job was one polled swap, ~10 lines of plain JS; no library to vendor or update. Revisit for the phone forms (#23) if they need it | #20 |
| 2026-12-06 | AI planning suggests, I decide: every suggestion is a draft I accept, edit or reject; the server checks suggestions before showing them | My schedule stays mine; a bad suggestion can't silently overwrite the day | #55 |
| 2026-12-06 | One-off appointments are tasks with a time, not a separate events table | One concept to edit and plan; the TV draws scheduled tasks on the timeline | #55 |
| 2026-12-06 | calenDAr is the main planner; Google/iCloud/Outlook sync is optional (off when `CALENDAR_ICS_URLS` is empty) | I want to plan my days myself, from phone or laptop, with AI help | #55 |
| 2026-12-06 | Events cached as one row per occurrence in Unix seconds; recurrence expanded at sync time for yesterday–tomorrow | The TV only shows today; plain integers make the today query and offline use trivial | #18 |
| 2026-12-06 | TV clock and timeline in 24-hour format; clock runs in the browser from the laptop's time | Compact and unambiguous from across the room; no server round trip each minute | #17 |
| 2026-12-06 | Project renamed Onkoes → **calenDAr**; lowercase `calendar` for the binary, package, paths and hostnames | calenDAr is the real name; lowercase is the norm for Linux commands and Cargo packages | #51 |
| 2026-12-05 | Taichi runs on AC; its dead battery will be replaced | Battery no longer holds a charge; a new one gives backup during power cuts | #47 |
| 2026-12-05 | TV's built-in timer not used (supersedes the timer rows); the ESP32 is the only automatic switch, by hand until then | My choice | #47 |
| 2026-12-05 | TV on/off and input by an ESP32 + IR LED driven by the server (supersedes the TV timer as the main switch; the timer stays as fallback) | The server knows my schedule; IR works without HDMI-CEC; Rust firmware is more practice | #42 |
| 2026-12-05 | No local LLM; use the Claude API | 4 GB RAM; Claude costs ~$1–3/month here; Ollama on my Mac later if wanted | #42 |
| 2026-12-05 | GPUI not used | Needs Vulkan; the Intel HD 4000 only has incomplete Vulkan 1.0 on Linux | #42 |
| 2026-12-05 | rs-fsrs for spaced repetition (supersedes ts-fsrs) | Same FSRS algorithm, in Rust | #42 |
| 2026-12-05 | Kiosk: Debian + cage + cog (supersedes Chromium kiosk on Raspberry Pi OS) | Much lighter than a desktop + Chromium on 4 GB | #42 |
| 2026-12-05 | Stack: one Rust binary, axum + sqlx/SQLite + askama + htmx (supersedes Next.js + Drizzle) | Next.js too heavy for 4 GB; Rust is what I'm studying; one small binary | #42 |
| 2026-12-05 | TV on/off with the Samsung's built-in On/Off Timer (supersedes HDMI-CEC) | Laptops have no HDMI-CEC; $0 and no code | #42 |
| 2026-12-05 | Hardware: ASUS Taichi 21 drives the TV; Raspberry Pi 5 4 GB is the fallback (supersedes Raspberry Pi 5) | Already owned; runs everything except a local LLM | #42 |
| 2026-12-05 | Replacing the TV's firmware ruled out | No known root for the non-smart C5000; 2010 chip too weak; risk of bricking | #42 |
| 2026-12-05 | End-of-day review: stats always, Claude summary on top | I want to see if I'm learning/advancing or wasting time; stats alone don't say what I learned | #34 |
| 2026-12-05 | Routine = weekly template of fixed-time blocks, not auto-scheduled | Predictable and simple; blocks can link to a project or study topic | #34 |
| 2026-12-05 | Study cards always rotate, even during events | My choice | #34 |
| 2026-12-05 | UI in English | My choice | #34 |
| 2026-12-05 | Build my own task editor (no Todoist/Notion sync) | My choice; keeps tasks, routine and review in one place | #34 |
| 2026-12-05 | Raspberry Pi 5 + web app in Chromium kiosk | One codebase, hosts server too, HDMI-CEC; hardware stays swappable | #2 |
| 2026-12-05 | Next.js + SQLite (Drizzle) on the Pi | One project for TV/phone/API; no DB server for a single user | #2 |
| 2026-12-05 | Calendars via ICS feeds, read-only | Works with Google/iCloud/Outlook, no OAuth | #2 |
| 2026-12-05 | ts-fsrs for spaced repetition | Proven algorithm, don't reinvent | #2 |
| 2026-12-05 | Poll every 30 s instead of websockets/SSE | Simplest thing that works for one screen; revisit in #31 | #2 |
| 2026-12-05 | TV: Samsung UN55C5000 (2010, 55" 1080p LCD). PC IN (VGA), component, LAN; HDMI on the side panel to confirm in #9 | From the TV's labels | #9 |

## 11. Open questions

- Should "Projects" blocks pull my GitHub commits for the day as extra evidence in the review?
- Weekly/monthly trend of the reviews (hours per block, streaks): wait until a few weeks of data exist.

Answering one: record it in the Decisions log and edit the affected issues.

---

## How this document is maintained

- **Same PR as the code.** A PR that changes a component, table, route, dependency, env variable, or deploy step updates the matching section here. The PR template has a checkbox for it.
- **Decisions** go in the Decisions log with the issue/PR number. Don't rewrite history.
- **Roadmap** lists milestones and epics only, with links. Add a row or link when an epic is created, closed or moved. Don't copy statuses here: the board is the source of truth.
- **"Planned" sections** (code layout, data model) become "current" when their issue merges. Drop the "planned" label then.
- The `gh-issue-flow` skill checks all of this when committing, opening PRs and closing issues.
