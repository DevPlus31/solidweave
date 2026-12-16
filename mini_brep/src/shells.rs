//! Solids with several shells: separate pieces, and hollows inside them.
//!
//! Each shell is a closed surface. One that bounds material from outside has
//! a positive volume by the divergence theorem; one round a hollow faces into
//! it, so its volume is negative. A piece is one outer shell and the hollows
//! directly inside it: a block with a cavity is one piece of two shells, a
//! bar cut in half is two pieces of one shell each.

use crate::{Brep, CoEdge, Edge, EdgeId, Face, FaceId, Loop, Shell, Vec3, VertexId};
use std::collections::HashMap;

impl Brep {
    fn shell_volume(&self, shell: &Shell) -> f64 {
        shell.faces.iter().map(|f| self.face_area_volume(&self.faces[f.0]).1).sum()
    }

    /// Whether `p` is inside a shell: the solid angle its triangles cover as
    /// seen from `p` is ±4π inside and 0 outside. `p` must not be on it.
    fn shell_contains(&self, shell: &Shell, p: Vec3) -> bool {
        let angle: f64 = shell
            .faces
            .iter()
            .flat_map(|f| self.tessellate_face(&self.faces[f.0]))
            .map(|t| {
                // Van Oosterom and Strackee's formula for one triangle.
                let [a, b, c] = t.map(|q| q - p);
                let (la, lb, lc) = (a.length(), b.length(), c.length());
                let d = la * lb * lc + a.dot(b) * lc + b.dot(c) * la + c.dot(a) * lb;
                2.0 * a.dot(b.cross(c)).atan2(d)
            })
            .sum();
        angle.abs() > std::f64::consts::TAU
    }

    /// The shells of each piece, its outer shell first, then its hollows.
    fn piece_shells(&self) -> Vec<Vec<usize>> {
        let volumes: Vec<f64> = self.shells.iter().map(|s| self.shell_volume(s)).collect();
        let outer: Vec<usize> = (0..self.shells.len()).filter(|&s| volumes[s] > 0.0).collect();
        let mut pieces: Vec<Vec<usize>> = outer.iter().map(|&s| vec![s]).collect();
        for s in (0..self.shells.len()).filter(|&s| volumes[s] <= 0.0) {
            // The smallest outer shell round a hollow is the one it is in:
            // any larger one has this piece inside a hollow of its own.
            let inside = self.shells[s].faces.first().and_then(|f| {
                let p = self.loop_points(&self.faces[f.0].outer)[0];
                (0..outer.len())
                    .filter(|&k| self.shell_contains(&self.shells[outer[k]], p))
                    .min_by(|&a, &b| volumes[outer[a]].total_cmp(&volumes[outer[b]]))
            });
            match inside {
                Some(k) => pieces[k].push(s),
                // Not a valid solid; kept, so that checks see it.
                None => pieces.push(vec![s]),
            }
        }
        pieces
    }

    /// (separate pieces, enclosed hollows)
    pub fn piece_counts(&self) -> (usize, usize) {
        if self.shells.len() == 1 {
            return (1, 0);
        }
        let pieces = self.piece_shells();
        (pieces.len(), self.shells.len() - pieces.len())
    }

    /// The solid's separate pieces, each a solid of its own whose first
    /// shell is the outer one and whose others are hollows.
    pub fn pieces(&self) -> Vec<Brep> {
        if self.shells.len() == 1 {
            return vec![self.clone()];
        }
        self.piece_shells().iter().map(|shells| self.extract(shells)).collect()
    }

    /// A solid of some of the shells, with only the entities they use.
    fn extract(&self, shells: &[usize]) -> Brep {
        let mut out = Brep::new();
        self.copy_shells(shells, &mut out);
        out
    }

    /// The solid with those hollows filled whose corners are all `new`.
    pub(crate) fn without_hollows(self, new: impl Fn(Vec3) -> bool) -> Brep {
        let filled = |s: &Shell| {
            let mut corners = s.faces.iter().flat_map(|f| &self.faces[f.0].outer.coedges).map(|c| self.point(self.edges[c.edge.0].start));
            corners.all(&new) && self.shell_volume(s) < 0.0
        };
        let keep: Vec<usize> = (0..self.shells.len()).filter(|&s| !filled(&self.shells[s])).collect();
        if keep.len() == self.shells.len() { self } else { self.extract(&keep) }
    }

    /// Solids that do not touch or overlap, as one of separate pieces.
    pub(crate) fn gathered(solids: &[&Brep]) -> Brep {
        let mut out = Brep::new();
        for b in solids {
            b.copy_shells(&(0..b.shells.len()).collect::<Vec<_>>(), &mut out);
        }
        out
    }

    fn copy_shells(&self, shells: &[usize], out: &mut Brep) {
        let mut vertices: HashMap<VertexId, VertexId> = HashMap::new();
        let mut edges: HashMap<EdgeId, EdgeId> = HashMap::new();
        for &s in shells {
            let mut faces = Vec::new();
            for f in &self.shells[s].faces {
                let face = &self.faces[f.0];
                let mut copy = |lp: &Loop| Loop {
                    coedges: lp
                        .coedges
                        .iter()
                        .map(|ce| {
                            let edge = *edges.entry(ce.edge).or_insert_with(|| {
                                let Edge { curve, start, end } = &self.edges[ce.edge.0];
                                let [start, end] = [start, end].map(|v| *vertices.entry(*v).or_insert_with(|| out.add_vertex(self.point(*v))));
                                out.add_edge(curve.clone(), start, end)
                            });
                            CoEdge { edge, forward: ce.forward }
                        })
                        .collect(),
                };
                let (outer, holes) = (copy(&face.outer), face.holes.iter().map(&mut copy).collect());
                out.faces.push(Face { outer, holes, ..face.clone() });
                faces.push(FaceId(out.faces.len() - 1));
            }
            out.add_shell(faces);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BooleanOp;

    fn cube(min: f64, size: f64) -> Brep {
        Brep::make_box(Vec3::new(min, min, min), size, size, size)
    }

    fn cut(a: &Brep, b: &Brep) -> Brep {
        a.boolean(b, BooleanOp::Difference).unwrap()
    }

    #[test]
    fn a_simple_solid_is_one_piece() {
        for b in [cube(0.0, 2.0), Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 3.0, 1.0)] {
            assert_eq!(b.piece_counts(), (1, 0));
            assert_eq!(b.pieces()[0].counts(), b.counts());
        }
    }

    #[test]
    fn a_bar_cut_in_half_is_two_pieces() {
        let bar = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0, 1.0);
        let split = cut(&bar, &Brep::make_box(Vec3::new(1.0, -1.0, -1.0), 1.0, 3.0, 3.0));
        assert_eq!(split.piece_counts(), (2, 0));
        let mut volumes: Vec<f64> = split.pieces().iter().map(Brep::volume).collect();
        volumes.sort_by(f64::total_cmp);
        assert!((volumes[0] - 1.0).abs() < 1e-9 && (volumes[1] - 3.0).abs() < 1e-9, "{volumes:?}");
        for p in split.pieces() {
            p.validate().unwrap();
            assert_eq!(p.counts(), (8, 12, 6));
        }
    }

    #[test]
    fn hollows_belong_to_the_piece_directly_round_them() {
        // A box in a hollow in a box, itself hollow: like nested dolls.
        let shell = cut(&cube(0.0, 10.0), &cube(1.0, 8.0));
        let doll = cut(&cube(2.0, 6.0), &cube(3.0, 4.0));
        let both = shell.boolean(&doll, BooleanOp::Union).unwrap();
        assert_eq!(both.shells.len(), 4);
        assert_eq!(both.piece_counts(), (2, 2));
        let mut volumes: Vec<f64> = both.pieces().iter().map(Brep::volume).collect();
        volumes.sort_by(f64::total_cmp);
        assert!((volumes[0] - (216.0 - 64.0)).abs() < 1e-9 && (volumes[1] - (1000.0 - 512.0)).abs() < 1e-9, "{volumes:?}");
        for p in both.pieces() {
            p.validate().unwrap();
            assert_eq!(p.shells.len(), 2);
            assert!(p.shell_volume(&p.shells[0]) > 0.0, "the outer shell comes first");
        }
    }

    #[test]
    fn pieces_can_be_joined_again() {
        let bar = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0, 1.0);
        let gap = Brep::make_box(Vec3::new(1.0, 0.0, 0.0), 1.0, 1.0, 1.0);
        let whole = cut(&bar, &gap).boolean(&gap, BooleanOp::Union).unwrap();
        assert_eq!(whole.piece_counts(), (1, 0));
        assert_eq!(whole.counts(), (8, 12, 6));
        assert!((whole.volume() - 5.0).abs() < 1e-9);
    }
}
