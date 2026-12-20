//! The commands `mate.sock` takes: sent by `cli`, run by `App::command`.

use crate::desktop::geometry::{Align, Place};

/// What `mate show`, `hide` and `toggle` ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Visibility {
    Show,
    Hide,
    Toggle,
}

/// A command on `mate.sock`; an output of `None` is the model's current one.
#[derive(Debug, PartialEq)]
pub enum Command {
    Stop,
    Info,
    Visibility(Visibility),
    Move(Option<String>, Place), // `mate move` and `mate sit`
    Scale(Option<String>, f64),
}

/// `<verb> [<value>] [-o <output>]`, the option anywhere after the verb; `cli::USAGE` lists the verbs.
pub fn parse_command(text: &str) -> Option<Command> {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let output = take_output(&mut words)?;
    let command = match words.as_slice() {
        ["move", rest @ ..] => Command::Move(output, parse_position(rest)?),
        ["sit", rest @ ..] => Command::Move(output, Place::Seat(parse_side(rest)?)),
        ["scale", value] => Command::Scale(output, value.parse().ok().filter(|v: &f64| v.is_finite())?),
        // The rest take no output.
        _ if output.is_some() => return None,
        ["stop"] => Command::Stop,
        ["info"] => Command::Info,
        ["show"] => Command::Visibility(Visibility::Show),
        ["hide"] => Command::Visibility(Visibility::Hide),
        ["toggle"] => Command::Visibility(Visibility::Toggle),
        _ => return None,
    };
    Some(command)
}

/// Removes `-o <output>` from `words`, returning the output; `None` if its value is missing or it is repeated.
pub fn take_output(words: &mut Vec<&str>) -> Option<Option<String>> {
    let is_option = |w: &&str| matches!(*w, "-o" | "--output");
    let Some(i) = words.iter().position(is_option) else { return Some(None) };
    let name = words.get(i + 1).filter(|w| !w.starts_with('-'))?.to_string();
    words.drain(i..i + 2);
    (!words.iter().any(is_option)).then_some(Some(name))
}

/// An integer coordinate, in logical pixels from the output's top or left.
fn px(w: &str) -> Option<Align> {
    w.parse::<i32>().ok().map(|v| Align::Px(v.into()))
}

fn align(w: &str, start: &str, end: &str) -> Option<Align> {
    match w {
        "center" => Some(Align::Middle),
        w if w == start => Some(Align::Start),
        w if w == end => Some(Align::End),
        _ => None,
    }
}

/// `mate sit`'s `left`, `center`, `right` or `<x>`, else `center`.
fn parse_side(words: &[&str]) -> Option<Align> {
    match words {
        [] => Some(Align::Middle),
        [w] => align(w, "left", "right").or_else(|| px(w)),
        _ => None,
    }
}

/// `mate move`'s `<top|center|bottom> <left|center|right>`, `center` or `<x> <y>`, else the startup spot.
fn parse_position(words: &[&str]) -> Option<Place> {
    Some(match words {
        [] => Place::Fresh,
        ["center"] => Place::At { x: Align::Middle, y: Align::Middle },
        [x, y] if px(x).is_some() => Place::At { x: px(x)?, y: px(y)? },
        [v, h] => Place::At { x: align(h, "left", "right")?, y: align(v, "top", "bottom")? },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_by_verb() {
        assert_eq!(parse_command("stop"), Some(Command::Stop));
        assert_eq!(parse_command("info"), Some(Command::Info));
        assert_eq!(parse_command("show"), Some(Command::Visibility(Visibility::Show)));
        assert_eq!(parse_command("hide"), Some(Command::Visibility(Visibility::Hide)));
        assert_eq!(parse_command("toggle\n"), Some(Command::Visibility(Visibility::Toggle)));
        assert_eq!(parse_command("scale 1.25"), Some(Command::Scale(None, 1.25)));
        assert_eq!(parse_command("scale 1.25 -o DP-1"), Some(Command::Scale(Some("DP-1".into()), 1.25)));
        for bad in
            ["", "shwo", "info now", "show -o DP-1", "stop now", "scale", "scale nan", "scale 1 2", "scale DP-1 1"]
        {
            assert_eq!(parse_command(bad), None, "{bad}");
        }
    }

    #[test]
    fn output_is_an_option_anywhere() {
        let want = Some(Command::Move(Some("DP-1".into()), Place::Fresh));
        assert_eq!(parse_command("move -o DP-1"), want);
        assert_eq!(parse_command("move --output DP-1"), want);
        let left = Some(Command::Move(Some("DP-1".into()), Place::Seat(Align::Start)));
        assert_eq!(parse_command("sit -o DP-1 left"), left);
        assert_eq!(parse_command("sit left -o DP-1"), left);
        for bad in ["move -o", "move -o -o", "move -o DP-1 -o DP-2", "move DP-1", "sit DP-1", "move -x DP-1"] {
            assert_eq!(parse_command(bad), None, "{bad}");
        }
    }

    #[test]
    fn move_parses_position() {
        let at = |x, y| Some(Command::Move(None, Place::At { x, y }));
        assert_eq!(parse_command("move"), Some(Command::Move(None, Place::Fresh)));
        assert_eq!(parse_command("move top left"), at(Align::Start, Align::Start));
        assert_eq!(parse_command("move bottom center"), at(Align::Middle, Align::End));
        assert_eq!(parse_command("move center"), at(Align::Middle, Align::Middle));
        assert_eq!(parse_command("move center right"), at(Align::End, Align::Middle));
        assert_eq!(parse_command("move 100 -20"), at(Align::Px(100.0), Align::Px(-20.0)));
        for bad in ["move left top", "move top", "move top left now", "move 100", "move 100 top", "move 1.5 2"] {
            assert_eq!(parse_command(bad), None, "{bad}");
        }
    }

    #[test]
    fn sit_parses_side() {
        let sit = |x| Some(Command::Move(None, Place::Seat(x)));
        assert_eq!(parse_command("sit"), sit(Align::Middle));
        assert_eq!(parse_command("sit left"), sit(Align::Start));
        assert_eq!(parse_command("sit right"), sit(Align::End));
        assert_eq!(parse_command("sit 300"), sit(Align::Px(300.0)));
        for bad in ["sit top", "sit left right", "sit 300 400"] {
            assert_eq!(parse_command(bad), None, "{bad}");
        }
    }
}
