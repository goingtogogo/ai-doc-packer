//! The one drawing of the onboarding: a folder and four papers, which move from step to step.

use std::time::Duration;

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Transformation, div, img, px, radians, svg,
};

use crate::assets::{FOLDER_BACK, FOLDER_FRONT, PAPER, PAPER_LINES, PAPER_SHADOW};
use crate::settings::OnboardingStep;
use crate::theme::{color, tokens};

const MOVE: Duration = Duration::from_millis(700);

/// Where each paper's place is measured from, and the space its pictures leave for the shadow.
const PAPER_LEFT: f32 = 174.0;
const PAPER_TOP: f32 = 30.0;
const MARGIN: f32 = 24.0;

/// How far a paper is from its place, in pixels, and how far it is turned, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    x: f32,
    y: f32,
    turn: f32,
}

const fn pose(x: f32, y: f32, turn: f32) -> Pose {
    Pose { x, y, turn }
}

/// The folder is a little lower in the last step, so the papers show over it.
fn folder_top(step: OnboardingStep) -> f32 {
    match step {
        OnboardingStep::Folder | OnboardingStep::Name => 42.0,
        OnboardingStep::Ai => 58.0,
    }
}

/// The papers in the order they are drawn: the last one is in front and gets the name.
fn poses(step: OnboardingStep) -> [Pose; 4] {
    match step {
        // Lying around the folder.
        OnboardingStep::Folder => [
            pose(-160.0, -6.0, -17.0),
            pose(-92.0, -26.0, 9.0),
            pose(96.0, -28.0, -8.0),
            pose(160.0, 4.0, 15.0),
        ],
        // In the folder.
        OnboardingStep::Name => [
            pose(-36.0, 0.0, -9.0),
            pose(34.0, -2.0, 8.0),
            pose(14.0, -8.0, 3.0),
            pose(-8.0, -26.0, 0.0),
        ],
        // Fanned out over the folder.
        OnboardingStep::Ai => [
            pose(-105.0, 6.0, -12.0),
            pose(-37.0, -12.0, -4.0),
            pose(37.0, -12.0, 4.0),
            pose(105.0, 6.0, 12.0),
        ],
    }
}

/// `done` of the way from one pose to the other, 0 to 1.
fn between(from: Pose, to: Pose, done: f32) -> Pose {
    let part = |from: f32, to: f32| from + (to - from) * done;
    Pose {
        x: part(from.x, to.x),
        y: part(from.y, to.y),
        turn: part(from.turn, to.turn),
    }
}

/// The drawing at `step`. The papers move there from `came_from`, or just lie there. GPUI skips
/// the movement when macOS is set to reduce motion.
pub(super) fn drawing(
    step: OnboardingStep,
    came_from: Option<OnboardingStep>,
    name: SharedString,
) -> Div {
    let all = div().absolute().inset_0();
    let all = match came_from {
        Some(from) => {
            let animation = Animation::new(MOVE).with_easing(cubic_bezier(0.2, 0.8, 0.2, 1.0));
            // Its own id for each step, so every change of step moves them.
            let id = ("papers", step as usize);
            all.with_animation(id, animation, move |all, done| {
                folder_and_papers(all, from, step, done, &name)
            })
            .into_any_element()
        }
        None => folder_and_papers(all, step, step, 1.0, &name).into_any_element(),
    };
    div()
        .relative()
        .flex_shrink_0()
        .w(px(420.0))
        .h(px(178.0))
        .child(all)
}

fn folder(picture: &'static str, top: f32) -> impl IntoElement {
    img(picture)
        .absolute()
        .left(px(130.0))
        .top(px(top))
        .w(px(160.0))
        .h(px(126.0))
}

fn folder_and_papers(
    all: Div,
    from: OnboardingStep,
    step: OnboardingStep,
    done: f32,
    name: &SharedString,
) -> Div {
    let top = folder_top(from) + (folder_top(step) - folder_top(from)) * done;
    let (from, to) = (poses(from), poses(step));
    let last = to.len() - 1;
    let papers = (0..to.len()).map(|ix| {
        let paper = paper(between(from[ix], to[ix], done));
        let paper = paper.when(ix == last, |paper| {
            paper.debug_selector(|| "front-paper".into())
        });
        // GPUI can't turn text, so the name shows only on a straight paper.
        let is_straight = done >= 1.0 && to[ix].turn == 0.0;
        if ix == last && is_straight && !name.is_empty() {
            paper.child(name_on_paper(name.clone()))
        } else {
            paper
        }
    });
    all.child(folder(FOLDER_BACK, top))
        .children(papers)
        .child(folder(FOLDER_FRONT, top))
}

fn paper(pose: Pose) -> Div {
    let colors = &tokens().colors;
    let layer = |picture, colour| {
        svg()
            .path(picture)
            .absolute()
            .inset_0()
            .size_full()
            .text_color(colour)
            .with_transformation(Transformation::rotate(radians(pose.turn.to_radians())))
    };
    div()
        .absolute()
        .left(px(PAPER_LEFT + pose.x - MARGIN))
        .top(px(PAPER_TOP + pose.y - MARGIN))
        .w(px(74.0 + 2.0 * MARGIN))
        .h(px(96.0 + 2.0 * MARGIN))
        .child(layer(PAPER_SHADOW, color(&colors.accent).opacity(0.17)))
        .child(layer(PAPER, color(&colors.background)))
        .child(layer(PAPER_LINES, color(&colors.tag_border)))
}

/// In the place of the paper's first line, or the first two.
fn name_on_paper(name: SharedString) -> impl IntoElement {
    let colors = &tokens().colors;
    div()
        .debug_selector(|| "name-on-paper".into())
        .absolute()
        .left(px(MARGIN + 9.0))
        .top(px(MARGIN + 7.0))
        .w(px(59.0))
        .line_clamp(2)
        .text_ellipsis()
        .bg(color(&colors.background))
        .text_size(px(9.0))
        .line_height(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(&colors.accent))
        .child(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_papers_start_in_one_step_and_end_in_the_other() {
        let from = poses(OnboardingStep::Folder)[3];
        let to = poses(OnboardingStep::Name)[3];
        assert_eq!(between(from, to, 0.0), from);
        assert_eq!(between(from, to, 1.0), to);
        assert_eq!(between(from, to, 0.5), pose(76.0, -11.0, 7.5));
    }

    /// The name is written on it, and GPUI can't turn text.
    #[test]
    fn the_paper_with_the_name_is_straight() {
        assert_eq!(poses(OnboardingStep::Name)[3].turn, 0.0);
    }
}
