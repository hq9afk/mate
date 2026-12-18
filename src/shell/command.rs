//! The commands `mate.sock` takes: sent by `cli`, run by `App::command`.

use crate::desktop::geometry::{Align, Place};

/// What `mate visibility` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Visibility {
    Show,
    Hide,
    Toggle,
}

/// A command on `mate.sock`, from `mate scale`, `visibility`, `move`, `sit` or `info`.
#[derive(Debug, PartialEq)]
pub enum Command {
    Scale(String, f64),
    Visibility(Visibility),
    Move(Option<String>, Place), // output, else the current one
    Info,
}

/// `scale <output> <scale>`, `visibility <show|hide|toggle>`, `move [<output>] [<top|center|bottom> <left|center|right> | center | <x> <y>]`, `sit [<output>] [left|center|right|<x>]` or `info`.
pub fn parse_command(text: &str) -> Option<Command> {
    let words: Vec<&str> = text.split_whitespace().collect();
    Some(match words.as_slice() {
        ["scale", name, value] => Command::Scale((*name).into(), value.parse().ok().filter(|v: &f64| v.is_finite())?),
        ["visibility", "show"] => Command::Visibility(Visibility::Show),
        ["visibility", "hide"] => Command::Visibility(Visibility::Hide),
        ["visibility", "toggle"] => Command::Visibility(Visibility::Toggle),
        ["move", rest @ ..] => parse_move(rest)?,
        ["sit", rest @ ..] => parse_sit(rest)?,
        ["info"] => Command::Info,
        _ => return None,
    })
}

/// An integer coordinate, in logical pixels from the output's top or left.
fn px(w: &str) -> Option<Align> {
    w.parse::<i32>().ok().map(|v| Align::Px(v.into()))
}

/**
`mate sit`'s words: an output unless the first is a position, then `left`, `center`, `right` or an `x`, else
`center`.
*/
fn parse_sit(words: &[&str]) -> Option<Command> {
    let x = |w: &str| match w {
        "left" => Some(Align::Start),
        "center" => Some(Align::Middle),
        "right" => Some(Align::End),
        w => px(w),
    };
    let (output, rest) = match words {
        [w, rest @ ..] if x(w).is_none() => (Some(w.to_string()), rest),
        _ => (None, words),
    };
    let at = match rest {
        [] => Align::Middle,
        [w] => x(w)?,
        _ => return None,
    };
    Some(Command::Move(output, Place::Seat(at)))
}

/// `mate move`'s words: an output unless the first is a vertical position or an `x`, then the position or `x y`.
fn parse_move(words: &[&str]) -> Option<Command> {
    let (output, rest) = match words {
        [w, rest @ ..] if !matches!(*w, "top" | "center" | "bottom") && px(w).is_none() => (Some(w.to_string()), rest),
        _ => (None, words),
    };
    let align = |w: &str, start, end| match w {
        "center" => Some(Align::Middle),
        w if w == start => Some(Align::Start),
        w if w == end => Some(Align::End),
        _ => None,
    };
    let place = match rest {
        [] if output.is_some() => Place::Fresh,
        ["center"] => Place::At { x: Align::Middle, y: Align::Middle },
        [x, y] if px(x).is_some() => Place::At { x: px(x)?, y: px(y)? },
        [v, h] => Place::At { x: align(h, "left", "right")?, y: align(v, "top", "bottom")? },
        _ => return None,
    };
    Some(Command::Move(output, place))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_by_verb() {
        assert_eq!(parse_command("scale DP-1 1.25"), Some(Command::Scale("DP-1".into(), 1.25)));
        assert_eq!(parse_command("visibility toggle\n"), Some(Command::Visibility(Visibility::Toggle)));
        assert_eq!(parse_command("visibility hide"), Some(Command::Visibility(Visibility::Hide)));
        assert_eq!(parse_command("visibility show"), Some(Command::Visibility(Visibility::Show)));
        assert_eq!(parse_command("DP-1 1.25"), None);
        assert_eq!(parse_command("scale DP-1 nan"), None);
        assert_eq!(parse_command("scale DP-1 1 2"), None);
        assert_eq!(parse_command("visibility maybe"), None);
        assert_eq!(parse_command("visibility show now"), None);
        assert_eq!(parse_command("info"), Some(Command::Info));
        assert_eq!(parse_command("info now"), None);
        assert_eq!(parse_command(""), None);
    }

    #[test]
    fn move_parses_output_and_position() {
        let at = |x, y| Place::At { x, y };
        let mv = |o: Option<&str>, p| Some(Command::Move(o.map(Into::into), p));
        assert_eq!(parse_command("move DP-1"), mv(Some("DP-1"), Place::Fresh));
        assert_eq!(parse_command("move top left"), mv(None, at(Align::Start, Align::Start)));
        assert_eq!(parse_command("move DP-1 bottom center"), mv(Some("DP-1"), at(Align::Middle, Align::End)));
        assert_eq!(parse_command("move center"), mv(None, at(Align::Middle, Align::Middle)));
        assert_eq!(parse_command("move center right"), mv(None, at(Align::End, Align::Middle)));
        assert_eq!(parse_command("move"), None);
        assert_eq!(parse_command("move left top"), None);
        assert_eq!(parse_command("move top"), None);
        assert_eq!(parse_command("move DP-1 top left now"), None);
        assert_eq!(parse_command("move 100 -20"), mv(None, at(Align::Px(100.0), Align::Px(-20.0))));
        assert_eq!(parse_command("move DP-1 0 1080"), mv(Some("DP-1"), at(Align::Px(0.0), Align::Px(1080.0))));
        assert_eq!(parse_command("move 100"), None);
        assert_eq!(parse_command("move 100 top"), None);
        assert_eq!(parse_command("move 1.5 2"), None);
    }

    #[test]
    fn sit_parses_output_and_side() {
        let sit = |o: Option<&str>, x| Some(Command::Move(o.map(Into::into), Place::Seat(x)));
        assert_eq!(parse_command("sit"), sit(None, Align::Middle));
        assert_eq!(parse_command("sit left"), sit(None, Align::Start));
        assert_eq!(parse_command("sit DP-1"), sit(Some("DP-1"), Align::Middle));
        assert_eq!(parse_command("sit DP-1 right"), sit(Some("DP-1"), Align::End));
        assert_eq!(parse_command("sit DP-1 top"), None);
        assert_eq!(parse_command("sit DP-1 left right"), None);
        assert_eq!(parse_command("sit 300"), sit(None, Align::Px(300.0)));
        assert_eq!(parse_command("sit DP-1 300"), sit(Some("DP-1"), Align::Px(300.0)));
        assert_eq!(parse_command("sit 300 400"), None);
    }
}
