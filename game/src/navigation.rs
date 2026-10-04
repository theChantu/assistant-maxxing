use std::{cmp::Reverse, collections::BinaryHeap};

use bevy::prelude::Vec2;

const CELL_SIZE: f32 = 40.0;
const CARDINAL_COST: u32 = 10;
const DIAGONAL_COST: u32 = 14;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NavigationObstacle {
    pub(crate) center: Vec2,
    pub(crate) size: Vec2,
}

pub(crate) fn next_navigation_direction(
    start: Vec2,
    goal: Vec2,
    bounds: Vec2,
    agent_size: Vec2,
    obstacles: &[NavigationObstacle],
) -> Vec2 {
    if segment_is_clear(start, goal, agent_size, obstacles) {
        return (goal - start).normalize_or_zero();
    }
    let grid = NavigationGrid::new(bounds, agent_size, obstacles);
    let start_index = grid.nearest_open_index(start);
    let goal_index = grid.nearest_open_index(goal);
    let Some(next_index) = grid.next_step(start_index, goal_index) else {
        return (goal - start).normalize_or_zero();
    };
    (grid.center(next_index) - start).normalize_or_zero()
}

pub(crate) fn has_line_of_sight(start: Vec2, goal: Vec2, obstacles: &[NavigationObstacle]) -> bool {
    segment_is_clear(start, goal, Vec2::splat(4.0), obstacles)
}

struct NavigationGrid {
    minimum: Vec2,
    width: usize,
    height: usize,
    blocked: Vec<bool>,
}

impl NavigationGrid {
    fn new(bounds: Vec2, agent_size: Vec2, obstacles: &[NavigationObstacle]) -> Self {
        let minimum = -bounds + agent_size / 2.0;
        let maximum = bounds - agent_size / 2.0;
        let width = (((maximum.x - minimum.x) / CELL_SIZE).floor() as usize).saturating_add(1);
        let height = (((maximum.y - minimum.y) / CELL_SIZE).floor() as usize).saturating_add(1);
        let mut grid = Self {
            minimum,
            width,
            height,
            blocked: vec![false; width.saturating_mul(height)],
        };
        for index in 0..grid.blocked.len() {
            let center = grid.center(index);
            grid.blocked[index] = obstacles
                .iter()
                .any(|obstacle| overlaps(center, agent_size, obstacle.center, obstacle.size));
        }
        grid
    }

    fn center(&self, index: usize) -> Vec2 {
        let x = index % self.width;
        let y = index / self.width;
        self.minimum + Vec2::new(x as f32 * CELL_SIZE, y as f32 * CELL_SIZE)
    }

    fn nearest_open_index(&self, position: Vec2) -> usize {
        let approximate_x = ((position.x - self.minimum.x) / CELL_SIZE).round() as isize;
        let approximate_y = ((position.y - self.minimum.y) / CELL_SIZE).round() as isize;
        let mut best = None;
        for y in 0..self.height {
            for x in 0..self.width {
                let index = y * self.width + x;
                if self.blocked[index] {
                    continue;
                }
                let grid_distance = (isize::try_from(x).expect("grid x fits") - approximate_x)
                    .abs()
                    + (isize::try_from(y).expect("grid y fits") - approximate_y).abs();
                let candidate = (grid_distance, index);
                if best.is_none_or(|current| candidate < current) {
                    best = Some(candidate);
                }
            }
        }
        best.map_or(0, |(_, index)| index)
    }

    fn next_step(&self, start: usize, goal: usize) -> Option<usize> {
        if start == goal {
            return Some(goal);
        }
        let mut frontier = BinaryHeap::from([(Reverse(0_u32), Reverse(0_u32), start)]);
        let mut cost = vec![u32::MAX; self.blocked.len()];
        let mut previous = vec![None; self.blocked.len()];
        cost[start] = 0;
        while let Some((_, Reverse(current_cost), current)) = frontier.pop() {
            if current == goal {
                break;
            }
            if current_cost != cost[current] {
                continue;
            }
            for (neighbor, step_cost) in self.neighbors(current) {
                let candidate_cost = current_cost.saturating_add(step_cost);
                if candidate_cost >= cost[neighbor] {
                    continue;
                }
                cost[neighbor] = candidate_cost;
                previous[neighbor] = Some(current);
                let priority = candidate_cost.saturating_add(self.heuristic(neighbor, goal));
                frontier.push((Reverse(priority), Reverse(candidate_cost), neighbor));
            }
        }
        previous[goal]?;
        let mut step = goal;
        while let Some(parent) = previous[step] {
            if parent == start {
                return Some(step);
            }
            step = parent;
        }
        None
    }

    fn neighbors(&self, index: usize) -> Vec<(usize, u32)> {
        let x = index % self.width;
        let y = index / self.width;
        let mut result = Vec::with_capacity(8);
        for (dx, dy) in [
            (-1, -1),
            (0, -1),
            (1, -1),
            (-1, 0),
            (1, 0),
            (-1, 1),
            (0, 1),
            (1, 1),
        ] {
            let Some(nx) = x.checked_add_signed(dx) else {
                continue;
            };
            let Some(ny) = y.checked_add_signed(dy) else {
                continue;
            };
            if nx >= self.width || ny >= self.height {
                continue;
            }
            let neighbor = ny * self.width + nx;
            if self.blocked[neighbor] {
                continue;
            }
            let diagonal = dx != 0 && dy != 0;
            if diagonal {
                let horizontal = y * self.width + nx;
                let vertical = ny * self.width + x;
                if self.blocked[horizontal] || self.blocked[vertical] {
                    continue;
                }
            }
            result.push((
                neighbor,
                if diagonal {
                    DIAGONAL_COST
                } else {
                    CARDINAL_COST
                },
            ));
        }
        result
    }

    fn heuristic(&self, first: usize, second: usize) -> u32 {
        let first_x = first % self.width;
        let first_y = first / self.width;
        let second_x = second % self.width;
        let second_y = second / self.width;
        let dx = first_x.abs_diff(second_x) as u32;
        let dy = first_y.abs_diff(second_y) as u32;
        let diagonal = dx.min(dy);
        diagonal * DIAGONAL_COST + (dx.max(dy) - diagonal) * CARDINAL_COST
    }
}

fn segment_is_clear(
    start: Vec2,
    goal: Vec2,
    agent_size: Vec2,
    obstacles: &[NavigationObstacle],
) -> bool {
    let distance = start.distance(goal);
    let steps = (distance / (CELL_SIZE / 2.0)).ceil().max(1.0) as u32;
    (0..=steps).all(|step| {
        let position = start.lerp(goal, step as f32 / steps as f32);
        !obstacles
            .iter()
            .any(|obstacle| overlaps(position, agent_size, obstacle.center, obstacle.size))
    })
}

fn overlaps(first: Vec2, first_size: Vec2, second: Vec2, second_size: Vec2) -> bool {
    let distance = (first - second).abs();
    distance.x <= (first_size.x + second_size.x) / 2.0
        && distance.y <= (first_size.y + second_size.y) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Vec2 = Vec2::new(560.0, 300.0);
    const AGENT: Vec2 = Vec2::splat(46.0);

    #[test]
    fn direct_navigation_points_at_an_unobstructed_target() {
        let direction = next_navigation_direction(
            Vec2::new(-200.0, 0.0),
            Vec2::new(200.0, 0.0),
            BOUNDS,
            AGENT,
            &[],
        );
        assert_eq!(direction, Vec2::X);
    }

    #[test]
    fn pathfinding_routes_around_blocking_cover() {
        let direction = next_navigation_direction(
            Vec2::new(-200.0, 0.0),
            Vec2::new(200.0, 0.0),
            BOUNDS,
            AGENT,
            &[NavigationObstacle {
                center: Vec2::ZERO,
                size: Vec2::new(150.0, 110.0),
            }],
        );
        assert!(direction.x > 0.0);
        assert!(direction.y.abs() > 0.1);
    }

    #[test]
    fn line_of_sight_is_blocked_by_cover() {
        let obstacle = NavigationObstacle {
            center: Vec2::ZERO,
            size: Vec2::new(150.0, 110.0),
        };
        assert!(!has_line_of_sight(
            Vec2::new(-200.0, 0.0),
            Vec2::new(200.0, 0.0),
            &[obstacle]
        ));
        assert!(has_line_of_sight(
            Vec2::new(-200.0, 150.0),
            Vec2::new(200.0, 150.0),
            &[obstacle]
        ));
    }

    #[test]
    fn diagonal_paths_do_not_cut_blocked_corners() {
        let grid = NavigationGrid {
            minimum: Vec2::ZERO,
            width: 2,
            height: 2,
            blocked: vec![false, true, false, false],
        };

        assert!(!grid.neighbors(0).iter().any(|(index, _)| *index == 3));
    }
}
