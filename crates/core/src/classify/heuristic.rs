//! Filename and keyword rules, no network: the chain's last hop and the eval floor. Kept
//! predictable, and never more confident than a model would be.

use crate::types::{DocType, DocumentFields};

/// Points for a type's title found anywhere in the document text.
const TITLE_WEIGHT: u32 = 3;
/// Extra points for the type whose title appears first, if it starts within
/// `HEADING_CHARS` of the start of the text: that is where documents name themselves.
const HEADING_BONUS: u32 = 3;
/// How far into the normalized text a title still counts as the heading. Long enough for
/// "united kingdom of great britain and northern ireland passport" (61 characters).
const HEADING_CHARS: usize = 80;
/// Points for a title phrase found in the filename. Same as the text: people usually name
/// files after what the document is ("p60-2025.pdf", "passport scan.jpg").
const FILE_WEIGHT: u32 = 3;
/// Points for a clue phrase found in the document text or the filename. Clues count in
/// the filename too, so a vague name like "statement.pdf" still gets a weak answer.
const CLUE_WEIGHT: u32 = 1;
/// The heuristic never reports more than this, so a model answer always looks more sure.
const MAX_CONFIDENCE: f64 = 0.9;

/// Title phrases are strong evidence, clues weak. Matched on whole words ("p45" not in
/// "ap450"), so plurals need their own entry.
struct Rule {
    doc_type: DocType,
    titles: &'static [&'static str],
    clues: &'static [&'static str],
}

/// One rule per type, in spec order; the earlier wins a tie. Phrases two types share are
/// clues, not titles, so they can't decide alone.
const RULES: &[Rule] = &[
    Rule {
        doc_type: DocType::Passport,
        titles: &["passport"],
        clues: &[
            "passport no",
            "passport number",
            "nationality",
            "date of expiry",
        ],
    },
    Rule {
        doc_type: DocType::DrivingLicence,
        titles: &[
            "driving licence",
            "driving license",
            "drivers licence",
            "drivers license",
            "driver licence",
            "driver license",
            "dvla",
        ],
        clues: &["licence number", "categories", "provisional"],
    },
    Rule {
        doc_type: DocType::Evisa,
        titles: &["evisa", "e visa", "immigration status"],
        clues: &["share code", "permission to stay", "right to work", "ukvi"],
    },
    Rule {
        doc_type: DocType::Brp,
        titles: &["biometric residence permit", "residence permit", "brp"],
        clues: &["card number", "type of permit", "place of issue"],
    },
    Rule {
        doc_type: DocType::RightToRent,
        titles: &["right to rent"],
        clues: &["share code", "check result", "landlord", "follow up check"],
    },
    Rule {
        doc_type: DocType::P60,
        titles: &["p60", "end of year certificate"],
        clues: &["tax year", "total for year", "employer paye reference"],
    },
    Rule {
        doc_type: DocType::P45,
        titles: &["p45", "employee leaving work"],
        clues: &["leaving date", "new employer", "employer paye reference"],
    },
    Rule {
        doc_type: DocType::Payslip,
        titles: &["payslip", "payslips", "pay slip", "pay slips", "pay advice"],
        clues: &[
            "net pay",
            "gross pay",
            "pay date",
            "pay period",
            "basic salary",
            "tax code",
            "national insurance",
        ],
    },
    Rule {
        doc_type: DocType::BankStatement,
        titles: &[
            "bank statement",
            "bank statements",
            "account statement",
            "account statements",
        ],
        clues: &[
            "statement",
            "statements",
            "sort code",
            "account number",
            "opening balance",
            "closing balance",
            "paid in",
            "paid out",
            "statement period",
        ],
    },
    Rule {
        doc_type: DocType::UtilityBill,
        titles: &[
            "utility bill",
            "utility bills",
            "energy bill",
            "electricity bill",
            "gas bill",
            "water bill",
        ],
        clues: &[
            "kwh",
            "electricity",
            "gas",
            "standing charge",
            "standing charges",
            "meter reading",
            "supply address",
            "billing period",
        ],
    },
    Rule {
        doc_type: DocType::CouncilTaxBill,
        titles: &["council tax"],
        clues: &[
            "valuation band",
            "annual charge",
            "instalments",
            "billing authority",
        ],
    },
    Rule {
        doc_type: DocType::TenancyAgreement,
        titles: &[
            "tenancy agreement",
            "assured shorthold",
            "lease agreement",
            "lease",
        ],
        clues: &[
            "tenancy",
            "landlord",
            "tenant",
            "deposit",
            "per calendar month",
        ],
    },
    Rule {
        doc_type: DocType::EmploymentLetter,
        titles: &[
            "employment letter",
            "confirmation of employment",
            "employment confirmation",
        ],
        clues: &[
            "to whom it may concern",
            "employed by",
            "annual salary",
            "permanent",
            "full time",
        ],
    },
    Rule {
        doc_type: DocType::Receipt,
        titles: &["receipt", "receipts"],
        clues: &["thank you for your purchase"],
    },
];

/// Classifies from the file name and text. Pass the name, not the path: folders like
/// "Tax" would count as evidence.
pub fn classify_heuristic(file_name: &str, text: &str) -> DocumentFields {
    let name = normalize(file_name);
    let body = normalize(text);

    let mut scores: Vec<RuleScore> = RULES.iter().map(|r| score_rule(r, &name, &body)).collect();

    // The heading bonus goes to one type only: the one whose title starts first.
    let mut heading: Option<(usize, usize)> = None; // (index into scores, position)
    for (i, rs) in scores.iter().enumerate() {
        if let Some((pos, _)) = rs.first_title {
            let earlier = match heading {
                Some((_, best_pos)) => pos < best_pos,
                None => true,
            };
            if pos < HEADING_CHARS && earlier {
                heading = Some((i, pos));
            }
        }
    }
    if let Some((i, _)) = heading {
        let rs = &mut scores[i];
        rs.score += HEADING_BONUS;
        if let Some((_, title)) = rs.first_title {
            rs.hits.insert(0, format!("'{title}' in heading"));
        }
    }

    let mut best: Option<&RuleScore> = None;
    for rs in &scores {
        // Strictly greater, so on a tie the earlier rule (spec order) keeps the win.
        let is_better = match best {
            Some(b) => rs.score > b.score,
            None => rs.score > 0,
        };
        if is_better {
            best = Some(rs);
        }
    }

    match best {
        Some(rs) => {
            // Evidence lists only our own keywords, never document text, so it is safe
            // to show in the UI next to "result from fallback".
            let evidence = format!("heuristic: {}", rs.hits.join(", "));
            fields(rs.doc_type, confidence(rs.score), Some(evidence))
        }
        None => fields(DocType::Other, 0.0, None),
    }
}

/// One rule's points, which phrases matched (for the evidence line), and where its first
/// title starts in the text (for the heading bonus).
struct RuleScore {
    doc_type: DocType,
    score: u32,
    hits: Vec<String>,
    first_title: Option<(usize, &'static str)>,
}

fn score_rule(rule: &Rule, name: &str, body: &str) -> RuleScore {
    let mut score = 0;
    let mut hits = Vec::new();

    // Titles: one hit at most per place, whichever title matched.
    let first_title = earliest_phrase(body, rule.titles);
    if let Some((_, title)) = first_title {
        score += TITLE_WEIGHT;
        hits.push(format!("'{title}' in text"));
    }
    if let Some((_, title)) = earliest_phrase(name, rule.titles) {
        score += FILE_WEIGHT;
        hits.push(format!("'{title}' in filename"));
    }

    for clue in rule.clues {
        if has_phrase(body, clue) {
            score += CLUE_WEIGHT;
            hits.push(format!("'{clue}' in text"));
        }
        if has_phrase(name, clue) {
            score += CLUE_WEIGHT;
            hits.push(format!("'{clue}' in filename"));
        }
    }

    RuleScore {
        doc_type: rule.doc_type,
        score,
        hits,
        first_title,
    }
}

/// The phrase starting earliest in `haystack`; on a tie the longer wins, so evidence
/// names the full title.
fn earliest_phrase(haystack: &str, phrases: &[&'static str]) -> Option<(usize, &'static str)> {
    let mut best: Option<(usize, &'static str)> = None;
    for &phrase in phrases {
        if let Some(pos) = haystack.find(&normalize(phrase)) {
            let better = match best {
                Some((best_pos, best_phrase)) => {
                    pos < best_pos || (pos == best_pos && phrase.len() > best_phrase.len())
                }
                None => true,
            };
            if better {
                best = Some((pos, phrase));
            }
        }
    }
    best
}

/// Score to 0.0..=MAX_CONFIDENCE with diminishing returns: one title (3 points) gives 0.5,
/// one clue 0.25.
fn confidence(score: u32) -> f64 {
    let s = f64::from(score);
    (s / (s + 3.0)).min(MAX_CONFIDENCE)
}

/// Lowercase words separated by single spaces, so `contains` matches whole words. A digit
/// before a letter splits too ("2025P60" → "2025 p60"), not the reverse ("p60").
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(' ');
    let mut prev_is_digit = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if prev_is_digit && c.is_alphabetic() {
                out.push(' ');
            }
            prev_is_digit = c.is_numeric();
            out.extend(c.to_lowercase());
        } else {
            prev_is_digit = false;
            if !out.ends_with(' ') {
                out.push(' ');
            }
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// True if `phrase` appears in already-normalized `haystack` as whole words.
fn has_phrase(haystack: &str, phrase: &str) -> bool {
    haystack.contains(&normalize(phrase))
}

fn fields(doc_type: DocType, confidence: f64, evidence: Option<String>) -> DocumentFields {
    DocumentFields {
        doc_type,
        confidence,
        person_name: None,
        issue_date: None,
        expiry_date: None,
        period_start: None,
        period_end: None,
        issuer: None,
        evidence,
    }
}

#[cfg(test)]
mod tests;
