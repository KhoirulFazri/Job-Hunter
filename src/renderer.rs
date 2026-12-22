use crate::db::Job;
use crate::gemini::{sanitize_no_dashes, TailoredContent};
use chrono::{Datelike, Local};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHROME_CANDIDATES: &[&str] = &[
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
];

const MONTHS_ID: &[&str] = &[
    "",
    "Januari",
    "Februari",
    "Maret",
    "April",
    "Mei",
    "Juni",
    "Juli",
    "Agustus",
    "September",
    "Oktober",
    "November",
    "Desember",
];

pub fn slugify(text: &str) -> String {
    let re = Regex::new(r"[^a-z0-9]+").unwrap();
    let lower = text.trim().to_lowercase();
    let slug = re.replace_all(&lower, "-").trim_matches('-').to_string();
    let clipped: String = slug.chars().take(55).collect();
    if clipped.is_empty() {
        "application".to_string()
    } else {
        clipped.trim_end_matches('-').to_string()
    }
}

fn esc(s: &str) -> String {
    sanitize_no_dashes(s)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn find_browser() -> Result<PathBuf, String> {
    if let Ok(env_bin) = std::env::var("CHROME_BIN") {
        let pb = PathBuf::from(env_bin.trim());
        if pb.exists() {
            return Ok(pb);
        }
    }
    for p in CHROME_CANDIDATES {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Ok(pb);
        }
    }
    Err("Chromium, Google Chrome, atau Microsoft Edge tidak ditemukan untuk merender PDF.".to_string())
}

fn format_date(lang: &str) -> String {
    let now = Local::now();
    if lang == "id" {
        format!(
            "{} {} {}",
            now.day(),
            MONTHS_ID[now.month() as usize],
            now.year()
        )
    } else {
        now.format("%B %d, %Y").to_string()
    }
}

fn get_str<'a>(val: &'a Value, ptr: &str) -> &'a str {
    val.pointer(ptr).and_then(|v| v.as_str()).unwrap_or("")
}

fn format_cert_text(profile: &Value) -> String {
    let title = get_str(profile, "/certificates/0/title");
    let issuer = get_str(profile, "/certificates/0/issuer");
    let year = get_str(profile, "/certificates/0/year");
    if title.is_empty() {
        return String::new();
    }
    if issuer.is_empty() {
        format!("{} ({})", title, year)
    } else {
        format!("{}, {} ({})", title, issuer, year)
    }
}

fn format_languages(profile: &Value) -> String {
    if let Some(arr) = profile.get("languages").and_then(|v| v.as_array()) {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                let n = item.get("name")?.as_str()?;
                let l = item.get("level")?.as_str()?;
                Some(format!("{n} ({l})"))
            })
            .collect();
        if !parts.is_empty() {
            return parts.join(", ");
        }
    }
    "Indonesian (Native), English (Intermediate)".to_string()
}

fn render_ats_html(profile: &Value, job: &Job, c: &TailoredContent, lang: &str) -> String {
    let name = esc(get_str(profile, "/personal/full_name"));
    let loc_line = esc(get_str(profile, "/personal/location"));
    let phone = esc(get_str(profile, "/personal/phone"));
    let email = esc(get_str(profile, "/personal/email"));
    let linkedin = esc(get_str(profile, "/personal/linkedin"));
    let linkedin_disp = esc(get_str(profile, "/personal/linkedin_display"));

    let edu_inst = esc(get_str(profile, "/education/0/institution"));
    let edu_loc = esc(get_str(profile, "/education/0/location"));
    let edu_period = esc(get_str(profile, "/education/0/period"));
    let edu_deg = esc(get_str(profile, "/education/0/degree"));
    let edu_gpa = esc(get_str(profile, "/education/0/gpa"));
    let edu_spec = esc(get_str(profile, "/education/0/specialization"));
    let edu_thesis = esc(get_str(profile, "/education/0/thesis"));
    let cert_url = esc(get_str(profile, "/certificates/0/url"));
    let cert_text = esc(&format_cert_text(profile));
    let lang_val = esc(&format_languages(profile));

    let (lbl_sum, lbl_exp, lbl_proj, lbl_edu, lbl_gpa, lbl_foc, lbl_the, lbl_sk, lbl_lc, lbl_cl) =
        if lang == "id" {
            (
                "Ringkasan Profesional",
                "Pengalaman Kerja",
                "Proyek Pilihan",
                "Pendidikan",
                "IPK",
                "Fokus",
                "Skripsi",
                "Keahlian, Bahasa &amp; Sertifikat",
                "Bahasa &amp; Sertifikat",
                "Sertifikat",
            )
        } else {
            (
                "Professional Summary",
                "Work Experience",
                "Selected Projects",
                "Education",
                "GPA",
                "Focus",
                "Thesis",
                "Skills, Languages &amp; Certificate",
                "Languages &amp; Certificate",
                "Certificate",
            )
        };

    let mut exp_html = String::new();
    for e in &c.experience {
        let bullets: String = e
            .bullets
            .iter()
            .map(|b| format!("<li>{}</li>", esc(b)))
            .collect();
        exp_html.push_str(&format!(
            "<div class=\"entry\"><div class=\"entry-row\"><div class=\"entry-title\">{} - {}</div><div class=\"entry-date\">{}</div></div><div class=\"entry-subtitle\">{}</div><ul>{}</ul></div>",
            esc(&e.company), esc(&e.location), esc(&e.period), esc(&e.role), bullets
        ));
    }

    let mut proj_html = String::new();
    for p in c.selected_projects.iter().take(4) {
        let bullets: String = p
            .bullets
            .iter()
            .map(|b| format!("<li>{}</li>", esc(b)))
            .collect();
        proj_html.push_str(&format!(
            "<div class=\"entry\"><div class=\"entry-row\"><div class=\"entry-title\">{}</div><div class=\"entry-date\">{}</div></div><div class=\"entry-tools\"><strong>Tools:</strong> {}</div><ul>{}</ul></div>",
            esc(&p.name), esc(&p.period), esc(&p.tools), bullets
        ));
    }

    let mut sk_html = String::new();
    for sg in c.skills_groups.iter().take(4) {
        sk_html.push_str(&format!(
            "<div class=\"skill-row\"><span class=\"skill-label\">{}:</span> {}</div>",
            esc(&sg.label),
            esc(&sg.items)
        ));
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
  <meta charset="UTF-8" />
  <title>{name} - CV ({title})</title>
  <style>
    @page {{ size: A4 portrait; margin: 8mm 11.5mm 8mm 11.5mm; }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{ font-family: "Calibri", "Segoe UI", Arial, Helvetica, sans-serif; font-size: 8.6pt; line-height: 1.24; color: #111827; background: #ffffff; -webkit-print-color-adjust: exact; print-color-adjust: exact; }}
    a {{ color: #111827; text-decoration: none; }}
    .header {{ text-align: center; margin-bottom: 5.5pt; }}
    .name {{ font-size: 16pt; font-weight: 700; letter-spacing: 0.6pt; text-transform: uppercase; color: #000000; margin-bottom: 2pt; }}
    .contact-line {{ font-size: 8.45pt; color: #1f2937; line-height: 1.32; }}
    .section {{ margin-top: 5pt; }}
    .section-title {{ font-size: 9.2pt; font-weight: 700; text-transform: uppercase; letter-spacing: 0.5pt; color: #000000; border-bottom: 1pt solid #111827; padding-bottom: 1.2pt; margin-bottom: 3.2pt; break-after: avoid; }}
    .summary-text {{ text-align: justify; font-size: 8.55pt; line-height: 1.25; }}
    .entry {{ margin-bottom: 4pt; break-inside: avoid; }}
    .entry:last-child {{ margin-bottom: 0; }}
    .entry-row {{ display: flex; justify-content: space-between; align-items: baseline; gap: 8pt; }}
    .entry-title {{ font-weight: 700; font-size: 8.9pt; color: #000000; }}
    .entry-date {{ font-weight: 700; font-size: 8.3pt; color: #111827; white-space: nowrap; }}
    .entry-subtitle {{ font-style: italic; font-size: 8.5pt; color: #1f2937; margin-bottom: 1.5pt; }}
    .entry-tools {{ font-size: 8.2pt; color: #374151; margin-bottom: 1.5pt; }}
    .entry-tools strong {{ color: #111827; }}
    ul {{ margin-left: 12pt; padding-left: 0; }}
    li {{ margin-bottom: 1.4pt; text-align: justify; }}
    li:last-child {{ margin-bottom: 0; }}
    .edu-detail {{ font-size: 8.45pt; margin-top: 1.3pt; color: #1f2937; }}
    .skill-row {{ margin-bottom: 1.5pt; font-size: 8.4pt; line-height: 1.25; }}
    .skill-row:last-child {{ margin-bottom: 0; }}
    .skill-label {{ font-weight: 700; color: #000000; }}
  </style>
</head>
<body>
  <header class="header">
    <div class="name">{name}</div>
    <div class="contact-line">{loc_line}</div>
    <div class="contact-line">{phone} &nbsp;|&nbsp; {email} &nbsp;|&nbsp; <a href="{linkedin}">{linkedin_disp}</a></div>
  </header>
  <section class="section">
    <h2 class="section-title">{lbl_sum}</h2>
    <p class="summary-text">{summary}</p>
  </section>
  <section class="section">
    <h2 class="section-title">{lbl_exp}</h2>
    {exp_html}
  </section>
  <section class="section">
    <h2 class="section-title">{lbl_proj}</h2>
    {proj_html}
  </section>
  <section class="section">
    <h2 class="section-title">{lbl_edu}</h2>
    <div class="entry">
      <div class="entry-row"><div class="entry-title">{edu_inst} - {edu_loc}</div><div class="entry-date">{edu_period}</div></div>
      <div class="edu-detail"><strong>{edu_deg}</strong> | <strong>{lbl_gpa}: {edu_gpa}</strong> &nbsp;|&nbsp; <strong>{lbl_foc}:</strong> {edu_spec}</div>
      <div class="edu-detail"><strong>{lbl_the}:</strong> <em>{edu_thesis}</em></div>
    </div>
  </section>
  <section class="section">
    <h2 class="section-title">{lbl_sk}</h2>
    {sk_html}
    <div class="skill-row"><span class="skill-label">{lbl_lc}:</span> {lang_val} &nbsp;|&nbsp; <strong>{lbl_cl}:</strong> <a href="{cert_url}" style="text-decoration: underline;">{cert_text}</a></div>
  </section>
</body>
</html>"#,
        title = esc(&job.title),
        summary = esc(&c.summary),
    )
}

fn render_corporate_html(profile: &Value, job: &Job, c: &TailoredContent, lang: &str) -> String {
    let name = esc(get_str(profile, "/personal/full_name"));
    let loc_line = esc(get_str(profile, "/personal/location"));
    let phone = esc(get_str(profile, "/personal/phone"));
    let email = esc(get_str(profile, "/personal/email"));
    let linkedin = esc(get_str(profile, "/personal/linkedin"));
    let linkedin_disp = esc(get_str(profile, "/personal/linkedin_display"));

    let edu_inst = esc(get_str(profile, "/education/0/institution"));
    let edu_loc = esc(get_str(profile, "/education/0/location"));
    let edu_period = esc(get_str(profile, "/education/0/period"));
    let edu_deg = esc(get_str(profile, "/education/0/degree"));
    let edu_gpa = esc(get_str(profile, "/education/0/gpa"));
    let edu_spec = esc(get_str(profile, "/education/0/specialization"));
    let edu_thesis = esc(get_str(profile, "/education/0/thesis"));
    let cert_url = esc(get_str(profile, "/certificates/0/url"));
    let cert_text = esc(&format_cert_text(profile));
    let lang_val = esc(&format_languages(profile));

    let (
        lbl_phone,
        lbl_sum,
        lbl_exp,
        lbl_kp,
        lbl_mp,
        lbl_edu,
        lbl_gpa,
        lbl_foc,
        lbl_the,
        lbl_sk,
        lbl_lc,
        lbl_lo,
        lbl_cl,
    ) = if lang == "id" {
        (
            "Telepon",
            "Ringkasan Profesional",
            "Pengalaman Kerja",
            "Proyek Utama",
            "Proyek Tambahan",
            "Pendidikan",
            "IPK",
            "Pemusatan Keahlian",
            "Skripsi",
            "Keahlian",
            "Bahasa &amp; Sertifikat",
            "Bahasa",
            "Sertifikat",
        )
    } else {
        (
            "Phone",
            "Summary",
            "Work Experience",
            "Key Projects",
            "Additional Projects",
            "Education",
            "GPA",
            "Specialization",
            "Thesis",
            "Skills",
            "Languages &amp; Certificate",
            "Languages",
            "Certificate",
        )
    };

    let mut exp_html = String::new();
    for e in &c.experience {
        let bullets: String = e
            .bullets
            .iter()
            .map(|b| format!("<li>{}</li>", esc(b)))
            .collect();
        exp_html.push_str(&format!(
            "<div class=\"entry\"><div class=\"entry-row\"><div class=\"entry-title\">{} - {}</div><div class=\"entry-date\">{}</div></div><div class=\"entry-subtitle\">{}</div><ul>{}</ul></div>",
            esc(&e.company), esc(&e.location), esc(&e.period), esc(&e.role), bullets
        ));
    }

    let mut p1_html = String::new();
    for p in c.selected_projects.iter().take(3) {
        let bullets: String = p
            .bullets
            .iter()
            .map(|b| format!("<li>{}</li>", esc(b)))
            .collect();
        p1_html.push_str(&format!(
            "<div class=\"entry\"><div class=\"entry-row\"><div class=\"entry-title\">{}</div><div class=\"entry-date\">{}</div></div><div class=\"entry-tools\"><strong>Tools:</strong> {}</div><ul>{}</ul></div>",
            esc(&p.name), esc(&p.period), esc(&p.tools), bullets
        ));
    }

    let mut p2_html = String::new();
    for p in c
        .selected_projects
        .iter()
        .skip(3)
        .chain(c.additional_projects.iter())
    {
        let bullets: String = p
            .bullets
            .iter()
            .map(|b| format!("<li>{}</li>", esc(b)))
            .collect();
        p2_html.push_str(&format!(
            "<div class=\"entry\"><div class=\"entry-row\"><div class=\"entry-title\">{}</div><div class=\"entry-date\">{}</div></div><div class=\"entry-tools\"><strong>Tools:</strong> {}</div><ul>{}</ul></div>",
            esc(&p.name), esc(&p.period), esc(&p.tools), bullets
        ));
    }

    let mut sk_rows = String::new();
    for sg in &c.skills_groups {
        sk_rows.push_str(&format!(
            "<tr><td class=\"skill-cat\">{}</td><td class=\"skill-sep\">:</td><td class=\"skill-val\">{}</td></tr>",
            esc(&sg.label), esc(&sg.items)
        ));
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
  <meta charset="UTF-8" />
  <title>{name} - CV Corporate ({title})</title>
  <style>
    @page {{ size: A4 portrait; margin: 10mm 13.5mm 10mm 13.5mm; }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{ font-family: "Calibri", "Segoe UI", Arial, Helvetica, sans-serif; font-size: 9pt; line-height: 1.3; color: #1f2937; background: #ffffff; -webkit-print-color-adjust: exact; print-color-adjust: exact; }}
    a {{ color: #0f3a66; text-decoration: none; }}
    .header {{ display: flex; justify-content: space-between; align-items: flex-start; gap: 14pt; padding-bottom: 8pt; border-bottom: 1.6pt solid #0f2a4a; margin-bottom: 8pt; }}
    .header-info {{ flex: 1; padding-top: 1pt; }}
    .name {{ font-size: 17.5pt; font-weight: 700; letter-spacing: 0.4pt; color: #0f2a4a; text-transform: uppercase; line-height: 1.12; margin-bottom: 3pt; }}
    .headline {{ font-size: 9.4pt; font-weight: 600; color: #334155; margin-bottom: 5pt; }}
    .contact-item {{ font-size: 8.7pt; color: #374151; line-height: 1.38; }}
    .contact-item strong {{ color: #111827; }}
    .photo-box {{ width: 24mm; height: 31mm; border: 1pt solid #cbd5e1; background: #f8fafc; overflow: hidden; flex-shrink: 0; }}
    .photo-box img {{ width: 100%; height: 100%; object-fit: cover; display: block; }}
    .section {{ margin-bottom: 8pt; }}
    .section:last-child {{ margin-bottom: 0; }}
    .section-title {{ font-size: 9.8pt; font-weight: 700; text-transform: uppercase; letter-spacing: 0.55pt; color: #0f2a4a; border-bottom: 1pt solid #cbd5e1; padding-bottom: 2pt; margin-bottom: 5pt; break-after: avoid; }}
    .summary-text {{ text-align: justify; font-size: 8.95pt; line-height: 1.34; color: #1f2937; }}
    .entry {{ margin-bottom: 6.5pt; break-inside: avoid; }}
    .entry:last-child {{ margin-bottom: 0; }}
    .entry-row {{ display: flex; justify-content: space-between; align-items: baseline; gap: 10pt; }}
    .entry-title {{ font-size: 9.3pt; font-weight: 700; color: #0f172a; }}
    .entry-date {{ font-size: 8.6pt; font-weight: 700; color: #0f2a4a; white-space: nowrap; }}
    .entry-subtitle {{ font-size: 8.9pt; font-style: italic; font-weight: 600; color: #334155; margin-top: 1pt; margin-bottom: 2pt; }}
    .entry-tools {{ font-size: 8.4pt; color: #475569; margin-top: 0.5pt; margin-bottom: 2pt; }}
    .entry-tools strong {{ color: #1e293b; }}
    ul {{ margin-left: 13pt; }}
    li {{ margin-bottom: 1.8pt; text-align: justify; }}
    li:last-child {{ margin-bottom: 0; }}
    .page-break {{ page-break-before: always; break-before: page; }}
    .edu-meta {{ font-size: 8.85pt; margin-top: 1.8pt; color: #1f2937; }}
    .skills-table {{ width: 100%; border-collapse: collapse; }}
    .skills-table td {{ padding: 2.6pt 4pt 2.6pt 0; vertical-align: top; font-size: 8.75pt; line-height: 1.3; border-bottom: 0.5pt solid #eef2f7; }}
    .skills-table tr:last-child td {{ border-bottom: none; }}
    .skill-cat {{ width: 30%; font-weight: 700; color: #0f2a4a; padding-right: 8pt; }}
    .skill-sep {{ width: 2%; color: #64748b; font-weight: 700; }}
    .skill-val {{ width: 68%; color: #1f2937; }}
    .languages-line {{ font-size: 8.9pt; color: #1f2937; }}
  </style>
</head>
<body>
  <header class="header">
    <div class="header-info">
      <div class="name">{name}</div>
      <div class="headline">{headline}</div>
      <div class="contact-item">{loc_line}</div>
      <div class="contact-item"><strong>{lbl_phone}:</strong> {phone} &nbsp;|&nbsp; <strong>Email:</strong> <a href="mailto:{email}">{email}</a></div>
      <div class="contact-item"><strong>LinkedIn:</strong> <a href="{linkedin}">{linkedin_disp}</a></div>
    </div>
    <div class="photo-box"><img src="photo.jpg" alt="{name}" /></div>
  </header>
  <section class="section"><h2 class="section-title">{lbl_sum}</h2><p class="summary-text">{summary}</p></section>
  <section class="section"><h2 class="section-title">{lbl_exp}</h2>{exp_html}</section>
  <section class="section"><h2 class="section-title">{lbl_kp}</h2>{p1_html}</section>
  <div class="page-break"></div>
  <section class="section"><h2 class="section-title">{lbl_mp}</h2>{p2_html}</section>
  <section class="section">
    <h2 class="section-title">{lbl_edu}</h2>
    <div class="entry">
      <div class="entry-row"><div class="entry-title">{edu_inst} - {edu_loc}</div><div class="entry-date">{edu_period}</div></div>
      <div class="edu-meta"><strong>{edu_deg}</strong> &nbsp;|&nbsp; <strong>{lbl_gpa}: {edu_gpa}</strong></div>
      <div class="edu-meta"><strong>{lbl_foc}:</strong> {edu_spec}</div>
      <div class="edu-meta"><strong>{lbl_the}:</strong> <em>{edu_thesis}</em></div>
    </div>
  </section>
  <section class="section"><h2 class="section-title">{lbl_sk}</h2><table class="skills-table">{sk_rows}</table></section>
  <section class="section">
    <h2 class="section-title">{lbl_lc}</h2>
    <div class="languages-line"><strong>{lbl_lo}:</strong> {lang_val}</div>
    <div class="languages-line" style="margin-top: 2.5pt;"><strong>{lbl_cl}:</strong> <a href="{cert_url}" style="text-decoration: underline;">{cert_text}</a></div>
  </section>
</body>
</html>"#,
        title = esc(&job.title),
        headline = esc(&c.headline),
        summary = esc(&c.summary),
    )
}

fn render_cover_letter_html(profile: &Value, job: &Job, c: &TailoredContent, lang: &str) -> String {
    let name = esc(get_str(profile, "/personal/full_name"));
    let loc_line = esc(get_str(profile, "/personal/location"));
    let phone = esc(get_str(profile, "/personal/phone"));
    let email = esc(get_str(profile, "/personal/email"));
    let linkedin = esc(get_str(profile, "/personal/linkedin"));
    let linkedin_disp = esc(get_str(profile, "/personal/linkedin_display"));
    let cl = &c.cover_letter;

    let (recipient, place) = if lang == "id" {
        (
            format!("Yth. Tim Rekrutmen {}", esc(&job.company)),
            "Di Tempat".to_string(),
        )
    } else {
        (
            format!("Hiring Team, {}", esc(&job.company)),
            esc(if job.location.is_empty() {
                "Indonesia"
            } else {
                &job.location
            }),
        )
    };

    let hl_html: String = cl
        .highlights
        .iter()
        .map(|h| {
            format!(
                "<li><strong>{}:</strong> {}</li>",
                esc(&h.title),
                esc(&h.detail)
            )
        })
        .collect();

    let date_str = format_date(lang);

    format!(
        r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
  <meta charset="UTF-8" />
  <title>Cover Letter - {name} ({company})</title>
  <style>
    @page {{ size: A4 portrait; margin: 14mm 18mm 14mm 18mm; }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{ font-family: "Calibri", "Segoe UI", Arial, Helvetica, sans-serif; font-size: 9.8pt; line-height: 1.42; color: #1f2937; background: #ffffff; -webkit-print-color-adjust: exact; print-color-adjust: exact; }}
    a {{ color: #0f3a66; text-decoration: none; }}
    .header {{ border-bottom: 1.6pt solid #0f2a4a; padding-bottom: 8pt; margin-bottom: 14pt; }}
    .name {{ font-size: 17pt; font-weight: 700; letter-spacing: 0.4pt; color: #0f2a4a; text-transform: uppercase; margin-bottom: 2.5pt; }}
    .subtitle {{ font-size: 9.4pt; font-weight: 600; color: #334155; margin-bottom: 4pt; }}
    .contact {{ font-size: 8.9pt; color: #374151; line-height: 1.4; }}
    .meta-row {{ display: flex; justify-content: space-between; align-items: flex-start; margin-bottom: 12pt; }}
    .recipient {{ font-size: 9.8pt; line-height: 1.4; }}
    .date {{ font-size: 9.8pt; color: #374151; white-space: nowrap; }}
    .subject {{ font-size: 10pt; font-weight: 700; color: #0f2a4a; margin-bottom: 11pt; }}
    .greeting {{ margin-bottom: 9pt; }}
    p {{ margin-bottom: 9pt; text-align: justify; }}
    .highlights {{ margin: 8pt 0 10pt 15pt; }}
    .highlights li {{ margin-bottom: 4.5pt; text-align: justify; }}
    .closing {{ margin-top: 12pt; break-inside: avoid; }}
    .sign-off {{ margin-bottom: 26pt; }}
    .sign-name {{ font-weight: 700; color: #0f2a4a; font-size: 10.2pt; }}
    .sign-contact {{ font-size: 8.9pt; color: #475569; margin-top: 2pt; }}
  </style>
</head>
<body>
  <header class="header">
    <div class="name">{name}</div>
    <div class="subtitle">{headline}</div>
    <div class="contact">{loc_line}<br />{phone} &nbsp;|&nbsp; <a href="mailto:{email}">{email}</a> &nbsp;|&nbsp; <a href="{linkedin}">{linkedin_disp}</a></div>
  </header>
  <div class="meta-row">
    <div class="recipient"><strong>{recipient}</strong><br />{place}</div>
    <div class="date">Jakarta, {date_str}</div>
  </div>
  <div class="subject">{subject}</div>
  <div class="greeting">{greeting}</div>
  <p>{opening}</p>
  <p>{bridge}</p>
  <ul class="highlights">{hl_html}</ul>
  <p>{motivation}</p>
  <p>{closing}</p>
  <div class="closing">
    <div class="sign-off">{sign_off}</div>
    <div class="sign-name">{name}</div>
    <div class="sign-contact">{phone} &nbsp;|&nbsp; {email} &nbsp;|&nbsp; {linkedin_disp}</div>
  </div>
</body>
</html>"#,
        company = esc(&job.company),
        headline = esc(&c.headline),
        subject = esc(&cl.subject),
        greeting = esc(&cl.greeting),
        opening = esc(&cl.opening),
        bridge = esc(&cl.bridge),
        motivation = esc(&cl.motivation),
        closing = esc(&cl.closing),
        sign_off = esc(&cl.sign_off),
    )
}

fn render_html_to_pdf(browser: &Path, html_path: &Path, pdf_path: &Path, tmp_dir: &Path) -> Result<(), String> {
    let abs_html = fs::canonicalize(html_path)
        .unwrap_or_else(|_| html_path.to_path_buf())
        .to_string_lossy()
        .replace(r"\\?\", "")
        .replace('\\', "/");
    let uri = if abs_html.starts_with('/') {
        format!("file://{abs_html}")
    } else {
        format!("file:///{abs_html}")
    };
    let abs_pdf = pdf_path.to_string_lossy().to_string();

    let output = Command::new(browser)
        .args([
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            &format!("--user-data-dir={}", tmp_dir.to_string_lossy()),
            "--no-pdf-header-footer",
            &format!("--print-to-pdf={abs_pdf}"),
            &uri,
        ])
        .output()
        .map_err(|e| format!("Gagal menjalankan browser untuk render PDF: {e}"))?;

    let _ = fs::remove_dir_all(tmp_dir);
    if !output.status.success() || !pdf_path.exists() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Render PDF gagal: {}", stderr.chars().take(250).collect::<String>()));
    }
    Ok(())
}

pub struct GeneratedArtifact {
    pub category: String,
    pub name: String,
    pub ext: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

pub fn build_application_package_sync(
    root_dir: &Path,
    profile: &Value,
    job: &Job,
    content: &TailoredContent,
    lang: &str,
    photo_bytes: Option<Vec<u8>>,
    use_temp_dir: bool,
) -> Result<(String, String, Vec<GeneratedArtifact>), String> {
    let browser = find_browser()?;
    let slug = if job.folder_slug.trim().is_empty() {
        slugify(&format!("{}-{}", job.company, job.title))
    } else {
        job.folder_slug.clone()
    };

    let app_dir = if use_temp_dir {
        std::env::temp_dir().join(format!(
            "jh_render_{}_{}_{}",
            job.id,
            lang,
            Local::now().timestamp_millis()
        ))
    } else {
        root_dir.join("applications").join(&slug)
    };
    let cv_cat = format!("cv-{lang}");
    let cv_dir = app_dir.join(&cv_cat);
    let cl_dir = app_dir.join("cover-letter");
    let html_dir = app_dir.join("templates-html");
    for d in [&cv_dir, &cl_dir, &html_dir] {
        fs::create_dir_all(d).map_err(|e| format!("Gagal membuat folder {d:?}: {e}"))?;
    }

    if let Some(bytes) = photo_bytes {
        let _ = fs::write(html_dir.join("photo.jpg"), bytes);
    } else {
        let master_photo = root_dir.join("master").join("photo.jpg");
        if master_photo.exists() {
            let _ = fs::copy(&master_photo, html_dir.join("photo.jpg"));
        }
    }

    let re = Regex::new(r"[^A-Za-z0-9]+").unwrap();
    let short_tag: String = re
        .replace_all(&slug, "_")
        .trim_matches('_')
        .chars()
        .take(32)
        .collect();
    let lang_tag = lang.to_uppercase();

    let name_tag: String = re
        .replace_all(get_str(profile, "/personal/full_name"), "_")
        .trim_matches('_')
        .chars()
        .take(24)
        .collect();
    let name_prefix = if name_tag.is_empty() {
        "Candidate".to_string()
    } else {
        name_tag
    };

    let ats_name = format!("CV_{name_prefix}_{short_tag}_{lang_tag}_ATS_1Page.pdf");
    let corp_name = format!("CV_{name_prefix}_{short_tag}_{lang_tag}_Corporate_2Page.pdf");
    let cl_pdf_name = format!("Cover_Letter_{name_prefix}_{short_tag}_{lang_tag}.pdf");
    let cl_md_name = format!("Cover_Letter_{short_tag}_{lang_tag}.md");

    let ats_html = html_dir.join(ats_name.replace(".pdf", ".html"));
    let corp_html = html_dir.join(corp_name.replace(".pdf", ".html"));
    let cl_html = html_dir.join(cl_pdf_name.replace(".pdf", ".html"));

    let ats_pdf = cv_dir.join(&ats_name);
    let corp_pdf = cv_dir.join(&corp_name);
    let cl_pdf = cl_dir.join(&cl_pdf_name);
    let cl_md = cl_dir.join(&cl_md_name);

    fs::write(&ats_html, sanitize_no_dashes(&render_ats_html(profile, job, content, lang)))
        .map_err(|e| format!("Gagal menulis ATS HTML: {e}"))?;
    fs::write(&corp_html, sanitize_no_dashes(&render_corporate_html(profile, job, content, lang)))
        .map_err(|e| format!("Gagal menulis Corporate HTML: {e}"))?;
    fs::write(&cl_html, sanitize_no_dashes(&render_cover_letter_html(profile, job, content, lang)))
        .map_err(|e| format!("Gagal menulis Cover Letter HTML: {e}"))?;

    let cl = &content.cover_letter;
    let hl_md: String = cl
        .highlights
        .iter()
        .map(|h| format!("- **{}:** {}\n", h.title, h.detail))
        .collect();
    let md_content = sanitize_no_dashes(&format!(
        "# Cover Letter - {} ({})\n\n## Versi Ringkas (Siap Copy-Paste)\n\n{}\n\n---\n\n## Versi Lengkap\n\n**{}**\n\n{}\n\n{}\n\n{}\n\n{}\n{}\n\n{}\n\n{}\n{}\n",
        job.title,
        job.company,
        cl.short_pitch,
        cl.subject,
        cl.greeting,
        cl.opening,
        cl.bridge,
        hl_md,
        cl.motivation,
        cl.closing,
        cl.sign_off,
        get_str(profile, "/personal/full_name")
    ));
    fs::write(&cl_md, &md_content).map_err(|e| format!("Gagal menulis Cover Letter MD: {e}"))?;

    let tmp_base = std::env::temp_dir();
    let ts = Local::now().timestamp_millis();
    render_html_to_pdf(&browser, &ats_html, &ats_pdf, &tmp_base.join(format!("jh_c_{ts}_1")))?;
    render_html_to_pdf(&browser, &corp_html, &corp_pdf, &tmp_base.join(format!("jh_c_{ts}_2")))?;
    render_html_to_pdf(&browser, &cl_html, &cl_pdf, &tmp_base.join(format!("jh_c_{ts}_3")))?;

    let mut artifacts = Vec::new();
    if use_temp_dir {
        let specs = [
            (cv_cat.as_str(), &ats_name, "pdf", "application/pdf", &ats_pdf),
            (cv_cat.as_str(), &corp_name, "pdf", "application/pdf", &corp_pdf),
            ("cover-letter", &cl_pdf_name, "pdf", "application/pdf", &cl_pdf),
            ("cover-letter", &cl_md_name, "md", "text/plain; charset=utf-8", &cl_md),
        ];
        for (cat, fname, ext, ctype, path) in specs {
            let bytes = fs::read(path).map_err(|e| format!("Gagal membaca file {fname}: {e}"))?;
            artifacts.push(GeneratedArtifact {
                category: cat.to_string(),
                name: fname.to_string(),
                ext: ext.to_string(),
                content_type: ctype.to_string(),
                bytes,
            });
        }
        let _ = fs::remove_dir_all(&app_dir);
    }

    Ok((slug, sanitize_no_dashes(&cl.short_pitch), artifacts))
}

#[derive(Debug, Clone, Serialize)]
pub struct AppFileEntry {
    pub name: String,
    pub category: String,
    pub rel_url: String,
    pub ext: String,
    pub size_bytes: u64,
}

pub fn list_application_files(root_dir: &Path, folder_slug: &str) -> Vec<AppFileEntry> {
    if folder_slug.trim().is_empty() {
        return Vec::new();
    }
    let app_dir = root_dir.join("applications").join(folder_slug);
    if !app_dir.exists() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_files(&app_dir, root_dir, "", &mut files);
    files.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
    files
}

fn collect_files(dir: &Path, root_dir: &Path, category: &str, out: &mut Vec<AppFileEntry>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if name == "templates-html" {
                    continue;
                }
                collect_files(&path, root_dir, &name, out);
            } else if path.is_file() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                if matches!(ext.as_str(), "pdf" | "md") {
                    if let Ok(rel) = path.strip_prefix(root_dir) {
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        out.push(AppFileEntry {
                            name,
                            category: if category.is_empty() {
                                "notes".to_string()
                            } else {
                                category.to_string()
                            },
                            rel_url: format!("/api/files/{rel_str}"),
                            ext,
                            size_bytes,
                        });
                    }
                }
            }
        }
    }
}
