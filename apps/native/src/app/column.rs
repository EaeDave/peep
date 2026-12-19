//! Em tela cheia assistindo: quem aparece na coluna de câmeras do canto. Sem GPUI, para o
//! `peep-eco` escolher do mesmo jeito.

use std::collections::HashMap;
use std::time::Instant;

/// Câmeras na coluna; as outras viram o "+N".
pub const MAX: usize = 3;

/// A largura de um bloco da coluna (16:9) numa tela de `window` pixels de largura.
pub fn width(window: f32) -> f32 {
    (window * 0.12).clamp(160., 280.)
}

/// Quem fica na coluna, de cima para baixo. `cameras` são as câmeras ligadas que podem aparecer,
/// na ordem da sala; `spoke`, quando cada pessoa falou pela última vez. Quem já está fica no
/// lugar; quem desligou a câmera sai e o lugar vai para o próximo da sala; quem fala de fora toma
/// o lugar de quem falou há mais tempo.
pub fn slots(
    previous: &[String],
    cameras: &[&str],
    spoke: &HashMap<String, Instant>,
) -> Vec<String> {
    let mut slots: Vec<String> = previous
        .iter()
        .filter(|identity| cameras.contains(&identity.as_str()))
        .take(MAX)
        .cloned()
        .collect();
    for camera in cameras {
        if slots.len() == MAX {
            break;
        }
        if !slots.iter().any(|slot| slot == camera) {
            slots.push((*camera).to_owned());
        }
    }
    let mut outside: Vec<(&str, Instant)> = cameras
        .iter()
        .filter(|camera| !slots.iter().any(|slot| slot == *camera))
        .filter_map(|camera| Some((*camera, *spoke.get(*camera)?)))
        .collect();
    // Quem falou por último primeiro: entra no lugar mais antigo antes dos outros.
    outside.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    for (camera, at) in outside {
        let Some((oldest, since)) = slots
            .iter()
            .enumerate()
            .map(|(index, slot)| (index, spoke.get(slot)))
            .min_by_key(|(_, since)| *since)
        else {
            break;
        };
        if since.is_some_and(|since| *since >= at) {
            break;
        }
        slots[oldest] = camera.to_owned();
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn fills_by_room_order_up_to_three() {
        let none = HashMap::new();
        assert_eq!(
            slots(&[], &["a", "b", "c", "d"], &none),
            ids(&["a", "b", "c"])
        );
        assert_eq!(slots(&[], &["a"], &none), ids(&["a"]));
        assert!(slots(&ids(&["a"]), &[], &none).is_empty());
    }

    #[test]
    fn who_is_in_stays_and_camera_off_frees_the_slot_for_room_order() {
        let none = HashMap::new();
        let before = ids(&["c", "a", "b"]);
        assert_eq!(slots(&before, &["a", "b", "c", "d"], &none), before);
        // A desligou: o lugar vai para o próximo da sala que está fora.
        assert_eq!(
            slots(&before, &["b", "c", "d", "e"], &none),
            ids(&["c", "b", "d"])
        );
    }

    #[test]
    fn speaking_from_outside_takes_the_slot_of_who_spoke_longest_ago() {
        let now = Instant::now();
        let at = |seconds| now + Duration::from_secs(seconds);
        let before = ids(&["a", "b", "c"]);
        let cameras = ["a", "b", "c", "d", "e"];
        let mut spoke = HashMap::from([("a".to_owned(), at(5)), ("c".to_owned(), at(3))]);
        // Ninguém de fora falou: nada muda.
        assert_eq!(slots(&before, &cameras, &spoke), before);
        // D fala: toma o lugar de B, que nunca falou.
        spoke.insert("d".to_owned(), at(10));
        let after = slots(&before, &cameras, &spoke);
        assert_eq!(after, ids(&["a", "d", "c"]));
        // E fala depois: sai C (falou em 3), D e A ficam.
        spoke.insert("e".to_owned(), at(11));
        assert_eq!(slots(&after, &cameras, &spoke), ids(&["a", "d", "e"]));
        // B falou antes de todos na coluna: não entra.
        spoke.insert("b".to_owned(), at(4));
        assert_eq!(
            slots(&ids(&["a", "d", "e"]), &cameras, &spoke),
            ids(&["a", "d", "e"])
        );
    }

    #[test]
    fn tile_width_is_12_percent_between_160_and_280() {
        assert_eq!(width(1920.), 230.4);
        assert_eq!(width(1000.), 160.);
        assert_eq!(width(3840.), 280.);
    }
}
