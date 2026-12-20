//! The device's logs and crash reports (developer tools), the iOS daemon's `ictl-daemon/src/devtools.rs` (`app_logs`,
//! `crash_reports`), its words. On Android both are `logcat`'s (spec 5.17): the log buffer already reaches back, so
//! nothing is captured beforehand; the crash buffer (`-b crash`) holds the reports.
//!
//! Read with adb on the device controlled ([`Remote`]): the agent isn't needed, as the iOS daemon reads its logs
//! without WDA. Nothing the caller wrote reaches the shell: `since` only as the time it makes, a process only as a
//! package id ([`is_package_id`]); `grep` and the rest are applied here.

use std::time::Duration;

use ictl_android::ops::ShellOutput;
use ictl_behavior::Failure;

use crate::apps::is_package_id;
use crate::tools::apps::Remote;

/// Longest crash report text returned (the iOS daemon's `MAX_REPORT_CHARS`)
pub(crate) const MAX_REPORT_CHARS: usize = 40_000;
/// A log line longer than this is cut, marked with `…` (the iOS daemon's `MAX_LINE_CHARS`)
const MAX_LINE_CHARS: usize = 600;
/// At most this many reports are listed (the iOS daemon's `crash_list`)
const MAX_LISTED: usize = 50;
/// The device's clock, as logcat's `-T` reads it: in its own time zone
const DATE: &str = "date '+%Y-%m-%d %H:%M:%S'";
/// The crash buffer
const CRASH_BUFFER: &str = "logcat -b crash -d -v threadtime";
/// `date` and `pidof` answer at once
const QUICK: Duration = Duration::from_secs(10);
/// An hour of the log buffer may be a few megabytes
const LOGCAT_TIMEOUT: Duration = Duration::from_secs(30);

/// One line as `logcat -v threadtime` prints it: `MM-DD HH:MM:SS.mmm  PID  TID L TAG: message`
#[derive(Debug, Clone, PartialEq)]
struct Line<'a> {
    date: &'a str,
    time: &'a str,
    pid: u32,
    level: char,
    tag: &'a str,
    /// The tag and the message, as printed
    text: &'a str,
    message: &'a str,
}

/// `line` read as [`Line`]; `None` for what isn't one (`--------- beginning of main`)
fn parse_line(line: &str) -> Option<Line<'_>> {
    let mut rest = line;
    let mut field = || {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        let (f, r) = rest.split_at(end);
        rest = r;
        Some(f)
    };
    let (date, time, pid, _tid, level) = (field()?, field()?, field()?, field()?, field()?);
    let ok = date.len() == 5 && date.as_bytes()[2] == b'-' && time.contains(':') && level.len() == 1;
    if !ok {
        return None;
    }
    let text = rest.strip_prefix(' ').unwrap_or(rest);
    let (tag, message) = text.split_once(": ").unwrap_or((text.trim_end_matches(':'), ""));
    Some(Line { date, time, pid: pid.parse().ok()?, level: level.chars().next()?, tag: tag.trim(), text, message })
}

/// The time `since_secs` before `now` (what [`DATE`] printed on the device) as logcat's `-T` takes it,
/// `MM-DD HH:MM:SS.mmm`; `None` when `now` isn't that
pub(crate) fn logcat_since(now: &str, since_secs: u64) -> Option<String> {
    let (date, time) = now.trim().split_once(' ')?;
    let num = |s: &str| s.parse::<i64>().ok();
    let d: Vec<i64> = date.split('-').map(num).collect::<Option<_>>()?;
    let t: Vec<i64> = time.split(':').map(num).collect::<Option<_>>()?;
    let (&[y, m, day], &[hh, mm, ss]) = (&d[..], &t[..]) else { return None };
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || !(0..24).contains(&hh) || !(0..60).contains(&mm) {
        return None;
    }
    if !(0..=60).contains(&ss) {
        return None;
    }
    let secs = days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 + ss - i64::try_from(since_secs).ok()?;
    let (days, of_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (_, m, day) = civil_from_days(days);
    Some(format!("{m:02}-{day:02} {:02}:{:02}:{:02}.000", of_day / 3600, of_day % 3600 / 60, of_day % 60))
}

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar (Howard Hinnant's `days_from_civil`)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day since 1970-01-01 (Howard Hinnant's `civil_from_days`)
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `line` cut to [`MAX_LINE_CHARS`], marked with `…`
fn cut(line: &str) -> String {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_owned(),
    }
}

/// A shell command that ran but failed
fn failed(cmd: &str, out: &ShellOutput) -> Failure {
    let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Failure::msg(ictl_l10n::trf!("`{cmd}` 以 {} 退出：{said}", "`{cmd}` exited with {}: {said}", out.code))
}

/// The pids `process` runs as, when it is a package id ([`is_package_id`]) that runs; empty otherwise
async fn pids_of(remote: &Remote, process: &str) -> Result<Vec<u32>, Failure> {
    if !is_package_id(process) {
        return Ok(Vec::new());
    }
    let out = remote.shell(&format!("pidof {process}"), QUICK).await?;
    // nothing running: `pidof` exits 1 and prints nothing
    let pids: Option<Vec<u32>> = out.text().split_whitespace().map(|p| p.parse().ok()).collect();
    Ok(if out.code == 0 { pids.unwrap_or_default() } else { Vec::new() })
}

/// The device's log from the last `since`: `logcat -d` from the device's own clock less `since`; the lines of
/// `process` (a package that runs: its pids; else the lines whose tag holds it, in any case), holding `grep` (in any
/// case), of level E or F alone with `errors_only`; the last `limit` of them. The iOS daemon's `app_logs`, its words
/// but the capture's: the device's log buffer already reaches back
pub(crate) async fn app_logs(
    remote: &Remote,
    process: &str,
    grep: &str,
    since: Duration,
    limit: usize,
    errors_only: bool,
) -> Result<String, Failure> {
    let now = remote.shell(DATE, QUICK).await?.text();
    let Some(from) = logcat_since(&now, since.as_secs()) else {
        let said = now.trim();
        return Err(Failure::msg(ictl_l10n::trf!(
            "读不懂设备的时间：{said}",
            "The device's time can't be read: {said}"
        )));
    };
    let process = process.trim();
    let pids = if process.is_empty() { Vec::new() } else { pids_of(remote, process).await? };
    let cmd = format!("logcat -d -v threadtime -T '{from}'");
    let out = remote.shell(&cmd, LOGCAT_TIMEOUT).await?;
    if out.code != 0 {
        return Err(failed(&cmd, &out));
    }
    let (tag, grep) = (process.to_lowercase(), grep.to_lowercase());
    let of_process = |line: &Line| {
        process.is_empty()
            || if pids.is_empty() { line.tag.to_lowercase().contains(&tag) } else { pids.contains(&line.pid) }
    };
    let all = out.text();
    let mut hits: Vec<String> = all
        .lines()
        .rev()
        .filter(|l| {
            parse_line(l).is_some_and(|line| {
                of_process(&line)
                    && (!errors_only || matches!(line.level, 'E' | 'F'))
                    && (grep.is_empty() || line.text.to_lowercase().contains(&grep))
            })
        })
        .take(limit)
        .map(cut)
        .collect();
    hits.reverse();
    let mut text =
        ictl_l10n::trf!("最近 {} 秒内 {} 行匹配:", "In the last {} s, {} lines match:", since.as_secs(), hits.len());
    if hits.is_empty() {
        text += ictl_l10n::tr!(" 没有。", " none.");
    }
    for l in hits {
        text.push('\n');
        text += &l;
    }
    Ok(text)
}

/// One crash report of the crash buffer: its lines as logcat printed them
#[derive(Debug)]
struct Report {
    name: String,
    /// The process that logged it (the app's for a Java crash, `crash_dump`'s for a native one): its later lines
    pid: u32,
    lines: Vec<String>,
}

/// Whether `message` starts a report: a Java crash (`FATAL EXCEPTION: <thread>`) or a native one's tombstone
/// (`*** *** ***`)
fn starts_report(message: &str) -> bool {
    message.starts_with("FATAL EXCEPTION") || message.starts_with("*** *** ***")
}

/// The process a report is about: `Process: <name>, PID: <n>` (Java), `Cmdline: <name>` or `>>> <name> <<<`
/// (native); its file name alone (a binary's path), as a report's name holds no `/`
fn crashed_process<'a>(messages: impl Iterator<Item = &'a str>) -> Option<String> {
    for m in messages {
        let name = if let Some(rest) = m.strip_prefix("Process: ") {
            rest.split(',').next()
        } else if let Some(rest) = m.strip_prefix("Cmdline: ") {
            rest.split_whitespace().next()
        } else if let Some((_, rest)) = m.split_once(">>> ") {
            rest.split(" <<<").next()
        } else {
            None
        };
        if let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) {
            return Some(name.rsplit('/').next().unwrap_or(name).to_owned());
        }
    }
    None
}

/// A name a report can be asked for by: no `/`, no `..`, nothing but letters, digits and `._:-`
fn safe_name(name: &str) -> String {
    let mut s: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || "._:-".contains(c) { c } else { '_' }).collect();
    while s.contains("..") {
        s = s.replace("..", ".");
    }
    s
}

/// The reports of the crash buffer `out`, oldest first, each named `"{time}-{process}"`, the time its first line's
/// (`MM-DD-HHMMSS.mmm`). A line belongs to the latest report its process started: two crashes logged at once don't mix
fn split_reports(out: &str) -> Vec<Report> {
    let mut reports: Vec<Report> = Vec::new();
    for raw in out.lines() {
        let Some(line) = parse_line(raw) else { continue };
        if starts_report(line.message) {
            let time = format!("{}-{}", line.date, line.time.replace(':', ""));
            reports.push(Report { name: time, pid: line.pid, lines: vec![raw.to_owned()] });
        } else if let Some(r) = reports.iter_mut().rev().find(|r| r.pid == line.pid) {
            r.lines.push(raw.to_owned());
        }
    }
    let mut names: Vec<String> = Vec::new();
    for r in &mut reports {
        let lines: Vec<Line> = r.lines.iter().filter_map(|l| parse_line(l)).collect();
        let process = crashed_process(lines.iter().map(|l| l.message))
            .unwrap_or_else(|| lines.first().map(|l| l.tag.to_owned()).unwrap_or_default());
        let base = safe_name(&format!("{}-{process}", r.name));
        let (mut name, mut n) = (base.clone(), 1);
        while names.contains(&name) {
            n += 1;
            name = format!("{base}-{n}");
        }
        names.push(name.clone());
        r.name = name;
    }
    reports
}

/// The crash reports of the crash buffer (`logcat -b crash`), newest first, those whose name holds `filter` (in any
/// case); or the report called `name`, cut to [`MAX_REPORT_CHARS`]. The iOS daemon's `crash_reports`, its words
pub(crate) async fn crash_reports(remote: &Remote, filter: &str, name: &str) -> Result<String, Failure> {
    if name.contains('/') || name.contains("..") {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "name 要是 iphone_crash_reports 列出的文件名",
            "name must be a file name listed by iphone_crash_reports"
        )));
    }
    let out = remote.shell(CRASH_BUFFER, LOGCAT_TIMEOUT).await?;
    if out.code != 0 {
        return Err(failed(CRASH_BUFFER, &out));
    }
    let reports = split_reports(&out.text());
    if !name.is_empty() {
        let Some(r) = reports.iter().find(|r| r.name == name) else {
            return Err(Failure::msg(ictl_l10n::trf!(
                "没有叫「{name}」的崩溃报告,用 iphone_crash_reports 列出",
                "No crash report is named “{name}”; list them with iphone_crash_reports"
            )));
        };
        let text = r.lines.join("\n");
        let n = text.chars().count();
        if n <= MAX_REPORT_CHARS {
            return Ok(text);
        }
        let head: String = text.chars().take(MAX_REPORT_CHARS).collect();
        return Ok(head
            + &ictl_l10n::trf!(
                "\n…(共 {n} 个字符,只返回前 {MAX_REPORT_CHARS} 个)",
                "\n… ({n} characters in total, only the first {MAX_REPORT_CHARS} returned)"
            ));
    }
    let f = filter.to_lowercase();
    let list: Vec<&str> = reports
        .iter()
        .rev()
        .map(|r| r.name.as_str())
        .filter(|n| f.is_empty() || n.to_lowercase().contains(&f))
        .take(MAX_LISTED)
        .collect();
    if list.is_empty() {
        return Ok(if filter.is_empty() {
            ictl_l10n::tr!("没有崩溃报告", "No crash reports").into()
        } else {
            ictl_l10n::trf!("没有包含「{filter}」的崩溃报告", "No crash reports containing “{filter}”")
        });
    }
    Ok(ictl_l10n::tr!(
        "崩溃报告(新的在前;用 name 取其中一份的内容):\n",
        "Crash reports (newest first; pass one as name to read it):\n"
    )
    .to_owned()
        + &list.join("\n"))
}
