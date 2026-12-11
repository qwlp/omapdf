//! Frame-coalesced touchscreen pinch geometry, independent of pointer emulation.
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    Started,
    Moved,
    Ended,
}

#[derive(Debug, PartialEq)]
pub(super) struct Update {
    pub position: [f32; 2],
    pub scale: f32,
    pub phase: Phase,
}

#[derive(Default)]
pub(super) struct TouchPinch {
    previous: Option<(f32, [f32; 2])>,
}

impl TouchPinch {
    pub fn update(&mut self, contacts: &BTreeMap<i32, [f32; 2]>) -> Option<Update> {
        let next = if contacts.len() == 2 {
            let mut points = contacts.values();
            let a = points.next().unwrap();
            let b = points.next().unwrap();
            let distance = (a[0] - b[0]).hypot(a[1] - b[1]);
            (distance >= 1. && distance.is_finite())
                .then_some((distance, [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.]))
        } else {
            None
        };
        let previous = self.previous.take();
        self.previous = next;
        match (previous, next) {
            (None, Some((_, position))) => Some(Update {
                position,
                scale: 1.,
                phase: Phase::Started,
            }),
            (Some((old, _)), Some((new, position))) => Some(Update {
                position,
                scale: new / old,
                phase: Phase::Moved,
            }),
            (Some((_, position)), None) => Some(Update {
                position,
                scale: 1.,
                phase: Phase::Ended,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_contacts_scale_around_their_moving_midpoint() {
        let mut pinch = TouchPinch::default();
        let mut contacts = BTreeMap::from([(7, [100., 200.])]);
        assert_eq!(pinch.update(&contacts), None);
        contacts.insert(2, [300., 200.]);
        assert_eq!(
            pinch.update(&contacts),
            Some(Update {
                position: [200., 200.],
                scale: 1.,
                phase: Phase::Started,
            })
        );
        contacts.insert(7, [50., 220.]);
        contacts.insert(2, [450., 220.]);
        assert_eq!(
            pinch.update(&contacts),
            Some(Update {
                position: [250., 220.],
                scale: 2.,
                phase: Phase::Moved,
            })
        );
        contacts.insert(7, [150., 220.]);
        contacts.insert(2, [350., 220.]);
        assert_eq!(pinch.update(&contacts).unwrap().scale, 0.5);
        contacts.remove(&7);
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Ended);
        assert_eq!(pinch.update(&contacts), None);
        contacts.insert(9, [250., 220.]);
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Started);
    }

    #[test]
    fn cancellation_extra_fingers_and_degenerate_contacts_reset_the_baseline() {
        let mut pinch = TouchPinch::default();
        let mut contacts = BTreeMap::from([(1, [0., 0.]), (2, [0., 0.])]);
        assert_eq!(pinch.update(&contacts), None);
        contacts.insert(2, [100., 0.]);
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Started);
        contacts.insert(3, [200., 0.]);
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Ended);
        contacts.remove(&3);
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Started);
        contacts.clear();
        assert_eq!(pinch.update(&contacts).unwrap().phase, Phase::Ended);
        assert_eq!(pinch.update(&contacts), None);
        contacts.extend([(1, [0., 0.]), (2, [f32::NAN, 0.])]);
        assert_eq!(pinch.update(&contacts), None);
    }
}
