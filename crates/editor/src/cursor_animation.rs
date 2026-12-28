// Cursor animation physics adapted from vscode-neovide-cursor:
// https://github.com/LengineerC/vscode-neovide-cursor
//
// Copyright (c) 2025 LengineerC
// Licensed under the MIT License:
// https://github.com/LengineerC/vscode-neovide-cursor/blob/main/LICENSE

use collections::HashMap;
use gpui::{Bounds, Pixels, Point, point, px, size};
use smallvec::SmallVec;
use std::time::{Duration, Instant};

const MAX_FRAME_DURATION: Duration = Duration::from_millis(33);
const SPRING_RESET_EPSILON: f32 = 0.001;
const SPRING_ACTIVE_EPSILON: f32 = 0.01;
const CORNER_ACTIVE_DISTANCE: f32 = 0.5;
const GEOMETRY_EPSILON: f32 = 0.01;
const SHORT_MOVE_THRESHOLD: f32 = 8.0;
const LEADING_SNAP_THRESHOLD: f32 = 0.5;
const SNAP_ANIMATION_LENGTH_SECONDS: f32 = 0.02;
const ANIMATION_RESET_THRESHOLD_SECONDS: f32 = 0.075;
const MAX_TRAIL_DISTANCE_FACTOR: f32 = 100.0;
const RANK_TRAIL_FACTORS: [f32; 4] = [1.0, 0.9, 0.5, 0.3];
const ANIMATION_LENGTH_SECONDS: f32 = 0.125;
const SHORT_ANIMATION_LENGTH_SECONDS: f32 = 0.05;
const TRAIL_SIZE: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogicalCursorPosition {
    pub row: u32,
    pub column: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AnimatedCursor {
    Trail([Point<Pixels>; 4]),
    Rectangle(Bounds<Pixels>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CursorViewport {
    content_origin: Point<Pixels>,
    text_bounds: Bounds<Pixels>,
    visible_bounds: Bounds<Pixels>,
    scroll_position: Point<f64>,
    scroll_pixel_position: Point<f64>,
    line_height: Pixels,
    em_advance: Pixels,
    scale_factor: f32,
}

impl CursorViewport {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        content_origin: Point<Pixels>,
        text_bounds: Bounds<Pixels>,
        visible_bounds: Bounds<Pixels>,
        scroll_position: Point<f64>,
        scroll_pixel_position: Point<f64>,
        line_height: Pixels,
        em_advance: Pixels,
        scale_factor: f32,
    ) -> Self {
        Self {
            content_origin,
            text_bounds,
            visible_bounds,
            scroll_position,
            scroll_pixel_position,
            line_height,
            em_advance,
            scale_factor,
        }
    }

    fn is_finite(self) -> bool {
        f32::from(self.content_origin.x).is_finite()
            && f32::from(self.content_origin.y).is_finite()
            && f32::from(self.text_bounds.origin.x).is_finite()
            && f32::from(self.text_bounds.origin.y).is_finite()
            && f32::from(self.text_bounds.size.width).is_finite()
            && f32::from(self.text_bounds.size.height).is_finite()
            && f32::from(self.visible_bounds.origin.x).is_finite()
            && f32::from(self.visible_bounds.origin.y).is_finite()
            && f32::from(self.visible_bounds.size.width).is_finite()
            && f32::from(self.visible_bounds.size.height).is_finite()
            && self.scroll_position.x.is_finite()
            && self.scroll_position.y.is_finite()
            && self.scroll_pixel_position.x.is_finite()
            && self.scroll_pixel_position.y.is_finite()
            && f32::from(self.line_height).is_finite()
            && f32::from(self.em_advance).is_finite()
            && self.scale_factor.is_finite()
            && self.scale_factor > 0.0
    }

    fn has_same_layout(self, other: Self) -> bool {
        self.content_origin == other.content_origin
            && self.text_bounds == other.text_bounds
            && self.line_height == other.line_height
            && self.em_advance == other.em_advance
            && self.scale_factor == other.scale_factor
    }
}

/// Matches GPUI's `round_half_toward_zero` used by `Window::pixel_snap` and Taffy layout.
fn round_half_toward_zero(value: f32) -> f32 {
    (value.abs() - 0.5).ceil().copysign(value)
}

fn snap_device_pixel(logical: f32, scale_factor: f32) -> f32 {
    round_half_toward_zero(logical * scale_factor)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DeviceRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl DeviceRect {
    fn from_geometry(geometry: CursorGeometry, scale_factor: f32) -> Self {
        let left = snap_device_pixel(geometry.origin.x, scale_factor);
        let top = snap_device_pixel(geometry.origin.y, scale_factor);
        let width = snap_device_pixel(geometry.width, scale_factor);
        let height = snap_device_pixel(geometry.height, scale_factor);
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn from_edges(bounds: Bounds<Pixels>, scale_factor: f32) -> Self {
        Self {
            left: snap_device_pixel(bounds.left().into(), scale_factor),
            top: snap_device_pixel(bounds.top().into(), scale_factor),
            right: snap_device_pixel(bounds.right().into(), scale_factor),
            bottom: snap_device_pixel(bounds.bottom().into(), scale_factor),
        }
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    fn area(self) -> f32 {
        (self.right - self.left).max(0.0) * (self.bottom - self.top).max(0.0)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Occluders {
    visible_device: DeviceRect,
    rects: SmallVec<[DeviceRect; 8]>,
}

impl Occluders {
    pub(crate) fn new(
        visible_bounds: Bounds<Pixels>,
        occluders: &[Bounds<Pixels>],
        scale_factor: f32,
    ) -> Self {
        if occluders.is_empty() {
            return Self::default();
        }
        let visible_device = DeviceRect::from_edges(visible_bounds, scale_factor);
        if visible_device.is_empty() {
            return Self::default();
        }
        let rects: SmallVec<[DeviceRect; 8]> = occluders
            .iter()
            .filter_map(|bounds| {
                let rect = DeviceRect::from_edges(*bounds, scale_factor).intersect(visible_device);
                (!rect.is_empty()).then_some(rect)
            })
            .collect();
        if rects.is_empty() {
            return Self::default();
        }
        Self {
            visible_device,
            rects,
        }
    }

    fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    fn covered_area(&self, rect: DeviceRect) -> f32 {
        let mut overlaps: SmallVec<[DeviceRect; 4]> = SmallVec::new();
        for &occluder in &self.rects {
            let overlap = occluder.intersect(rect);
            if !overlap.is_empty() {
                overlaps.push(overlap);
            }
        }
        match overlaps.as_slice() {
            [] => 0.0,
            [only] => only.area(),
            _ => union_area(&overlaps),
        }
    }

    fn exposed_area(&self, rect: DeviceRect, visible_device: DeviceRect) -> (DeviceRect, f32) {
        let visible = rect.intersect(visible_device);
        if visible.is_empty() {
            return (visible, 0.0);
        }
        let exposed = (visible.area() - self.covered_area(visible)).max(0.0);
        (visible, exposed)
    }

    fn exit_edge(
        &self,
        rect: DeviceRect,
        target: DeviceRect,
        vertical: bool,
        moving_forward: bool,
        require_full_clear: bool,
    ) -> Option<f32> {
        let (target_start, target_end, visible_start, visible_end) = if vertical {
            (
                target.top,
                target.bottom,
                self.visible_device.top,
                self.visible_device.bottom,
            )
        } else {
            (
                target.left,
                target.right,
                self.visible_device.left,
                self.visible_device.right,
            )
        };
        let mut exit_edge: Option<f32> = None;
        for &occluder in &self.rects {
            if occluder.intersect(rect).is_empty() {
                continue;
            }
            let (start, end) = if vertical {
                (occluder.top, occluder.bottom)
            } else {
                (occluder.left, occluder.right)
            };
            if moving_forward {
                if end >= visible_end {
                    continue;
                }
                let clears = if require_full_clear {
                    target_start >= end
                } else {
                    target_end > end
                };
                if clears {
                    exit_edge = Some(exit_edge.map_or(end, |best| best.min(end)));
                }
            } else {
                if start <= visible_start {
                    continue;
                }
                let clears = if require_full_clear {
                    target_end <= start
                } else {
                    target_start < start
                };
                if clears {
                    exit_edge = Some(exit_edge.map_or(start, |best| best.max(start)));
                }
            }
        }
        exit_edge
    }
}

fn union_area(rects: &[DeviceRect]) -> f32 {
    let mut x_edges: SmallVec<[f32; 8]> = SmallVec::with_capacity(rects.len() * 2);
    for rect in rects {
        x_edges.push(rect.left);
        x_edges.push(rect.right);
    }
    x_edges.sort_by(f32::total_cmp);
    x_edges.dedup();

    let mut vertical_spans: SmallVec<[(f32, f32); 4]> = SmallVec::new();
    let mut total_area = 0.0;
    for pair in x_edges.windows(2) {
        let (strip_left, strip_right) = (pair[0], pair[1]);
        let strip_width = strip_right - strip_left;
        if strip_width <= 0.0 {
            continue;
        }
        vertical_spans.clear();
        for rect in rects {
            if rect.left <= strip_left && rect.right >= strip_right {
                vertical_spans.push((rect.top, rect.bottom));
            }
        }
        if vertical_spans.is_empty() {
            continue;
        }
        vertical_spans.sort_by(|left, right| left.0.total_cmp(&right.0));
        let mut merged_top = vertical_spans[0].0;
        let mut merged_bottom = vertical_spans[0].1;
        let mut covered_height = 0.0;
        for &(top, bottom) in &vertical_spans[1..] {
            if top <= merged_bottom {
                merged_bottom = merged_bottom.max(bottom);
            } else {
                covered_height += merged_bottom - merged_top;
                merged_top = top;
                merged_bottom = bottom;
            }
        }
        covered_height += merged_bottom - merged_top;
        total_area += strip_width * covered_height;
    }
    total_area
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct AnimationPoint {
    x: f32,
    y: f32,
}

impl AnimationPoint {
    fn length(self) -> f32 {
        self.x.hypot(self.y)
    }

    fn normalized(self) -> Self {
        let length = self.length();
        if length == 0.0 || !length.is_finite() {
            return Self::default();
        }

        Self {
            x: self.x / length,
            y: self.y / length,
        }
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl std::ops::Add for AnimationPoint {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }
}

impl std::ops::Sub for AnimationPoint {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CursorGeometry {
    origin: AnimationPoint,
    width: f32,
    height: f32,
}

impl CursorGeometry {
    fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self {
            origin: AnimationPoint {
                x: bounds.origin.x.into(),
                y: bounds.origin.y.into(),
            },
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        }
    }

    fn center(self) -> AnimationPoint {
        AnimationPoint {
            x: self.origin.x + self.width / 2.0,
            y: self.origin.y + self.height / 2.0,
        }
    }

    fn is_finite(self) -> bool {
        self.origin.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    fn has_same_size(self, other: Self) -> bool {
        nearly_equal(self.width, other.width) && nearly_equal(self.height, other.height)
    }

    fn has_same_origin(self, other: Self) -> bool {
        nearly_equal(self.origin.x, other.origin.x) && nearly_equal(self.origin.y, other.origin.y)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct DampedSpringAnimation {
    position: f32,
    velocity: f32,
}

impl DampedSpringAnimation {
    fn update(&mut self, elapsed_seconds: f32, animation_length: f32) -> bool {
        if !elapsed_seconds.is_finite()
            || elapsed_seconds < 0.0
            || !animation_length.is_finite()
            || animation_length <= elapsed_seconds
            || self.position.abs() < SPRING_RESET_EPSILON
        {
            self.reset();
            return false;
        }

        if elapsed_seconds == 0.0 {
            return self.position.abs() >= SPRING_ACTIVE_EPSILON;
        }

        let angular_frequency = 4.0 / animation_length;
        let initial_position = self.position;
        let combined_velocity = self.position * angular_frequency + self.velocity;
        let decay = (-angular_frequency * elapsed_seconds).exp();
        self.position = (initial_position + combined_velocity * elapsed_seconds) * decay;
        self.velocity = decay
            * (-initial_position * angular_frequency
                - combined_velocity * elapsed_seconds * angular_frequency
                + combined_velocity);

        if !self.position.is_finite()
            || !self.velocity.is_finite()
            || self.position.abs() < SPRING_RESET_EPSILON
        {
            self.reset();
            return false;
        }

        self.position.abs() >= SPRING_ACTIVE_EPSILON
    }

    fn reset(&mut self) {
        self.position = 0.0;
        self.velocity = 0.0;
    }
}

#[derive(Clone, Copy, Debug)]
struct Corner {
    relative_position: AnimationPoint,
    current_position: AnimationPoint,
    target_position: AnimationPoint,
    horizontal_animation: DampedSpringAnimation,
    vertical_animation: DampedSpringAnimation,
    animation_length: f32,
}

impl Corner {
    fn new(relative_position: AnimationPoint) -> Self {
        Self {
            relative_position,
            current_position: AnimationPoint::default(),
            target_position: AnimationPoint::default(),
            horizontal_animation: DampedSpringAnimation::default(),
            vertical_animation: DampedSpringAnimation::default(),
            animation_length: 0.0,
        }
    }

    fn destination(self, geometry: CursorGeometry) -> AnimationPoint {
        let center = geometry.center();
        AnimationPoint {
            x: center.x + self.relative_position.x * geometry.width,
            y: center.y + self.relative_position.y * geometry.height,
        }
    }

    fn direction_alignment(self, geometry: CursorGeometry) -> f32 {
        let travel_direction = (self.destination(geometry) - self.current_position).normalized();
        let corner_direction = self.relative_position.normalized();
        travel_direction.x * corner_direction.x + travel_direction.y * corner_direction.y
    }

    fn snap(&mut self, geometry: CursorGeometry) {
        let destination = self.destination(geometry);
        self.current_position = destination;
        self.target_position = destination;
        self.horizontal_animation.reset();
        self.vertical_animation.reset();
    }

    fn retarget(&mut self, geometry: CursorGeometry, rank: usize) {
        let destination = self.destination(geometry);
        let horizontal_jump =
            (destination.x - self.target_position.x) / geometry.width.max(f32::EPSILON);
        let vertical_jump =
            (destination.y - self.target_position.y) / geometry.height.max(f32::EPSILON);
        let normalized_jump = AnimationPoint {
            x: horizontal_jump,
            y: vertical_jump,
        }
        .normalized();
        let corner_direction = self.relative_position.normalized();
        let leading_alignment =
            normalized_jump.x * corner_direction.x + normalized_jump.y * corner_direction.y;
        let is_short_jump = horizontal_jump.abs() <= SHORT_MOVE_THRESHOLD
            && vertical_jump.abs() <= SPRING_RESET_EPSILON;

        let base_animation_length = if is_short_jump {
            ANIMATION_LENGTH_SECONDS.min(SHORT_ANIMATION_LENGTH_SECONDS)
        } else {
            ANIMATION_LENGTH_SECONDS
        };
        let reference_animation_length = if leading_alignment > LEADING_SNAP_THRESHOLD {
            SNAP_ANIMATION_LENGTH_SECONDS
        } else {
            base_animation_length * RANK_TRAIL_FACTORS[rank.min(3)]
        };
        self.animation_length = base_animation_length
            + (reference_animation_length - base_animation_length) * TRAIL_SIZE;

        if self.animation_length > ANIMATION_RESET_THRESHOLD_SECONDS {
            self.horizontal_animation.reset();
            self.vertical_animation.reset();
        }

        self.target_position = destination;
        self.horizontal_animation.position = destination.x - self.current_position.x;
        self.vertical_animation.position = destination.y - self.current_position.y;
    }

    fn update(&mut self, elapsed_seconds: f32, max_trail_distance: f32) -> bool {
        self.horizontal_animation
            .update(elapsed_seconds, self.animation_length);
        self.vertical_animation
            .update(elapsed_seconds, self.animation_length);
        self.horizontal_animation.position = self
            .horizontal_animation
            .position
            .clamp(-max_trail_distance, max_trail_distance);
        self.vertical_animation.position = self
            .vertical_animation
            .position
            .clamp(-max_trail_distance, max_trail_distance);
        self.current_position = AnimationPoint {
            x: self.target_position.x - self.horizontal_animation.position,
            y: self.target_position.y - self.vertical_animation.position,
        };
        self.horizontal_animation.position.abs() > CORNER_ACTIVE_DISTANCE
            || self.vertical_animation.position.abs() > CORNER_ACTIVE_DISTANCE
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct AxisSpring {
    current: f32,
    target: f32,
    spring: DampedSpringAnimation,
    animation_length: f32,
}

impl AxisSpring {
    fn snap(&mut self, value: f32) {
        self.current = value;
        self.target = value;
        self.spring.reset();
        self.animation_length = 0.0;
    }

    fn translate(&mut self, delta: f32) {
        self.current += delta;
        self.target += delta;
    }

    fn set_current(&mut self, value: f32) {
        self.current = value;
        self.spring.position = self.target - value;
        self.spring.velocity = 0.0;
        if self.animation_length <= 0.0 && self.spring.position.abs() >= SPRING_RESET_EPSILON {
            self.animation_length = ANIMATION_LENGTH_SECONDS;
        }
    }

    fn sync_target(&mut self, target: f32) {
        if self.target == target {
            return;
        }
        if self.spring.position == 0.0 && self.spring.velocity == 0.0 {
            self.current = target;
            self.target = target;
        } else {
            self.target = target;
            self.spring.position = target - self.current;
        }
    }

    fn retarget(&mut self, target: f32, animation_length: f32, reset_velocity: bool) {
        self.animation_length = animation_length;
        if reset_velocity {
            self.spring.reset();
        }
        self.target = target;
        self.spring.position = target - self.current;
    }

    fn update(&mut self, elapsed_seconds: f32) -> bool {
        self.spring.update(elapsed_seconds, self.animation_length);
        self.current = self.target - self.spring.position;
        self.is_active()
    }

    fn is_active(self) -> bool {
        self.spring.position.abs() > CORNER_ACTIVE_DISTANCE
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RectangleAnimation {
    center_x: AxisSpring,
    center_y: AxisSpring,
    width: AxisSpring,
    height: AxisSpring,
}

impl RectangleAnimation {
    fn current_geometry(self) -> CursorGeometry {
        CursorGeometry {
            origin: AnimationPoint {
                x: self.center_x.current - self.width.current / 2.0,
                y: self.center_y.current - self.height.current / 2.0,
            },
            width: self.width.current,
            height: self.height.current,
        }
    }

    fn target_geometry(self) -> CursorGeometry {
        CursorGeometry {
            origin: AnimationPoint {
                x: self.center_x.target - self.width.target / 2.0,
                y: self.center_y.target - self.height.target / 2.0,
            },
            width: self.width.target,
            height: self.height.target,
        }
    }

    fn current_bounds(self) -> Bounds<Pixels> {
        let geometry = self.current_geometry();
        Bounds {
            origin: point(px(geometry.origin.x), px(geometry.origin.y)),
            size: size(px(geometry.width), px(geometry.height)),
        }
    }

    fn snap(&mut self, geometry: CursorGeometry) {
        let center = geometry.center();
        self.center_x.snap(center.x);
        self.center_y.snap(center.y);
        self.width.snap(geometry.width);
        self.height.snap(geometry.height);
    }

    fn translate(&mut self, delta: AnimationPoint) {
        self.center_x.translate(delta.x);
        self.center_y.translate(delta.y);
    }

    fn retarget(&mut self, geometry: CursorGeometry) {
        let target_center = geometry.center();
        let x_changed = !nearly_equal(target_center.x, self.center_x.target);
        let y_changed = !nearly_equal(target_center.y, self.center_y.target);
        let width_changed = !nearly_equal(geometry.width, self.width.target);
        let height_changed = !nearly_equal(geometry.height, self.height.target);

        let horizontal_jump =
            (target_center.x - self.center_x.target) / geometry.width.max(f32::EPSILON);
        let is_short_horizontal_move =
            !y_changed && !height_changed && horizontal_jump.abs() <= SHORT_MOVE_THRESHOLD;
        let move_duration = if is_short_horizontal_move {
            ANIMATION_LENGTH_SECONDS.min(SHORT_ANIMATION_LENGTH_SECONDS)
        } else {
            ANIMATION_LENGTH_SECONDS
        };

        let reset_position_velocity = move_duration > ANIMATION_RESET_THRESHOLD_SECONDS;
        if x_changed {
            self.center_x
                .retarget(target_center.x, move_duration, reset_position_velocity);
        } else {
            self.center_x.sync_target(target_center.x);
        }
        if y_changed {
            self.center_y
                .retarget(target_center.y, move_duration, reset_position_velocity);
        } else {
            self.center_y.sync_target(target_center.y);
        }
        if width_changed {
            self.width.retarget(geometry.width, move_duration, true);
        } else {
            self.width.sync_target(geometry.width);
        }
        if height_changed {
            self.height.retarget(geometry.height, move_duration, true);
        } else {
            self.height.sync_target(geometry.height);
        }
    }

    fn advance(&mut self, elapsed_seconds: f32) -> bool {
        let x_active = self.center_x.update(elapsed_seconds);
        let y_active = self.center_y.update(elapsed_seconds);
        let width_active = self.width.update(elapsed_seconds);
        let height_active = self.height.update(elapsed_seconds);
        x_active || y_active || width_active || height_active
    }

    fn is_active(self) -> bool {
        self.center_x.is_active()
            || self.center_y.is_active()
            || self.width.is_active()
            || self.height.is_active()
    }

    fn constrain(&mut self, viewport: CursorViewport, occluders: &Occluders) {
        let scale_factor = viewport.scale_factor;
        let visible_device = DeviceRect::from_edges(viewport.visible_bounds, scale_factor);
        constrain_axis_to_viewport(
            &mut self.center_x,
            &mut self.width,
            visible_device.left,
            visible_device.right,
            scale_factor,
        );
        constrain_axis_to_viewport(
            &mut self.center_y,
            &mut self.height,
            visible_device.top,
            visible_device.bottom,
            scale_factor,
        );
        self.constrain_to_occluders(visible_device, occluders, scale_factor);
    }

    fn constrain_to_occluders(
        &mut self,
        visible_device: DeviceRect,
        occluders: &Occluders,
        scale_factor: f32,
    ) {
        let size_animating = (self.width.target - self.width.current).abs() > f32::EPSILON
            || (self.height.target - self.height.current).abs() > f32::EPSILON;
        if (occluders.is_empty() && !size_animating) || visible_device.is_empty() {
            return;
        }

        let target_device = DeviceRect::from_geometry(self.target_geometry(), scale_factor);
        let (target_visible, target_exposed) =
            occluders.exposed_area(target_device, visible_device);
        if target_visible.is_empty() || target_exposed <= 0.0 {
            return;
        }
        let require_half_of_full =
            target_visible == target_device && target_exposed * 2.0 >= target_device.area();
        let require_half_of_visible =
            !require_half_of_full && target_exposed * 2.0 >= target_visible.area();

        let is_satisfied = |geometry: CursorGeometry| -> bool {
            let device = DeviceRect::from_geometry(geometry, scale_factor);
            let (visible, exposed) = occluders.exposed_area(device, visible_device);
            if visible.is_empty() {
                return false;
            }
            if require_half_of_full {
                exposed * 2.0 >= device.area()
            } else if require_half_of_visible {
                exposed * 2.0 >= visible.area()
            } else {
                exposed > 0.0
            }
        };

        let max_iterations = occluders.rects.len() + 2;
        for _ in 0..=max_iterations {
            let current_geometry = self.current_geometry();
            if is_satisfied(current_geometry) {
                return;
            }
            let current_device = DeviceRect::from_geometry(current_geometry, scale_factor);
            let current_visible = current_device.intersect(visible_device);
            if current_visible.is_empty() {
                return;
            }

            // Prefer an axis whose destination completely clears the intersecting occluder so
            // diagonal moves don't prematurely snap an axis whose target still overlaps it.
            // Within each tier, prefer a move that satisfies visibility immediately (avoiding
            // stepping into a second occluder), then lower hidden ratio, then shorter travel.
            let mut best_center_move: Option<(bool, f32)> = None;
            if !occluders.is_empty() {
                for require_full_clear in [true, false] {
                    let mut best_score: Option<(bool, f32, f32)> = None;
                    for vertical in [true, false] {
                        let (axis, current_size, current_size_device) = if vertical {
                            (
                                self.center_y,
                                self.height.current,
                                (current_device.bottom - current_device.top).max(1.0),
                            )
                        } else {
                            (
                                self.center_x,
                                self.width.current,
                                (current_device.right - current_device.left).max(1.0),
                            )
                        };
                        if (axis.target - axis.current).abs() <= GEOMETRY_EPSILON {
                            continue;
                        }
                        let moving_forward = axis.target > axis.current;
                        let Some(edge) = occluders.exit_edge(
                            current_visible,
                            target_visible,
                            vertical,
                            moving_forward,
                            require_full_clear,
                        ) else {
                            continue;
                        };
                        let new_center = if moving_forward {
                            (edge / scale_factor + current_size / 2.0)
                                .clamp(axis.current, axis.target)
                        } else {
                            ((edge - current_size_device) / scale_factor + current_size / 2.0)
                                .clamp(axis.target, axis.current)
                        };
                        let displacement = (new_center - axis.current).abs();
                        if displacement <= f32::EPSILON {
                            continue;
                        }

                        let mut candidate = *self;
                        if vertical {
                            candidate.center_y.current = new_center;
                        } else {
                            candidate.center_x.current = new_center;
                        }
                        let candidate_geometry = candidate.current_geometry();
                        let satisfied = is_satisfied(candidate_geometry);
                        let candidate_device =
                            DeviceRect::from_geometry(candidate_geometry, scale_factor);
                        let (candidate_visible, candidate_exposed) =
                            occluders.exposed_area(candidate_device, visible_device);
                        let denominator = if require_half_of_full {
                            candidate_device.area()
                        } else {
                            candidate_visible.area()
                        };
                        let hidden_ratio = if denominator > 0.0 {
                            1.0 - (candidate_exposed / denominator).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };

                        let is_better = match best_score {
                            None => true,
                            Some((best_satisfied, best_hidden_ratio, best_displacement)) => {
                                if satisfied != best_satisfied {
                                    satisfied
                                } else if !satisfied
                                    && (hidden_ratio - best_hidden_ratio).abs() > 1e-4
                                {
                                    hidden_ratio < best_hidden_ratio
                                } else {
                                    displacement < best_displacement
                                }
                            }
                        };
                        if is_better {
                            best_score = Some((satisfied, hidden_ratio, displacement));
                            best_center_move = Some((vertical, new_center));
                        }
                    }
                    if best_center_move.is_some() {
                        break;
                    }
                }
            }

            if let Some((vertical, new_center)) = best_center_move {
                if vertical {
                    self.center_y.set_current(new_center);
                } else {
                    self.center_x.set_current(new_center);
                }
                continue;
            }

            let width_animating = (self.width.target - self.width.current).abs() > f32::EPSILON;
            let height_animating = (self.height.target - self.height.current).abs() > f32::EPSILON;
            if !width_animating && !height_animating {
                break;
            }

            let geometry_with_size = |width: f32, height: f32| CursorGeometry {
                origin: AnimationPoint {
                    x: self.center_x.current - width / 2.0,
                    y: self.center_y.current - height / 2.0,
                },
                width,
                height,
            };

            let width_candidate = (width_animating
                && is_satisfied(geometry_with_size(self.width.target, self.height.current)))
            .then(|| {
                minimal_monotonic_value(self.width.current, self.width.target, |width| {
                    is_satisfied(geometry_with_size(width, self.height.current))
                })
            });
            let height_candidate = (height_animating
                && is_satisfied(geometry_with_size(self.width.current, self.height.target)))
            .then(|| {
                minimal_monotonic_value(self.height.current, self.height.target, |height| {
                    is_satisfied(geometry_with_size(self.width.current, height))
                })
            });

            match (width_candidate, height_candidate) {
                (Some(new_width), Some(new_height)) => {
                    if (new_width - self.width.current).abs()
                        <= (new_height - self.height.current).abs()
                    {
                        self.width.set_current(new_width);
                    } else {
                        self.height.set_current(new_height);
                    }
                    return;
                }
                (Some(new_width), None) => {
                    self.width.set_current(new_width);
                    return;
                }
                (None, Some(new_height)) => {
                    self.height.set_current(new_height);
                    return;
                }
                (None, None) => {
                    if width_animating
                        && height_animating
                        && is_satisfied(geometry_with_size(self.width.target, self.height.target))
                    {
                        let fraction = minimal_monotonic_value(0.0, 1.0, |fraction| {
                            let width = self.width.current
                                + (self.width.target - self.width.current) * fraction;
                            let height = self.height.current
                                + (self.height.target - self.height.current) * fraction;
                            is_satisfied(geometry_with_size(width, height))
                        });
                        let new_width = if fraction == 1.0 {
                            self.width.target
                        } else {
                            self.width.current + (self.width.target - self.width.current) * fraction
                        };
                        let new_height = if fraction == 1.0 {
                            self.height.target
                        } else {
                            self.height.current
                                + (self.height.target - self.height.current) * fraction
                        };
                        self.width.set_current(new_width);
                        self.height.set_current(new_height);
                    }
                    break;
                }
            }
        }
    }
}

/// Finds the value closest to `current` in `[current, target]` (or `[target, current]`)
/// for which `satisfies` returns `true`, assuming `satisfies(target)` is `true`.
fn minimal_monotonic_value(current: f32, target: f32, satisfies: impl Fn(f32) -> bool) -> f32 {
    let mut low = 0.0_f32;
    let mut high = 1.0_f32;
    for _ in 0..16 {
        let mid = (low + high) * 0.5;
        if satisfies(current + (target - current) * mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    if high == 1.0 {
        target
    } else {
        current + (target - current) * high
    }
}

fn constrain_axis_to_viewport(
    axis: &mut AxisSpring,
    size_axis: &mut AxisSpring,
    visible_min: f32,
    visible_max: f32,
    scale_factor: f32,
) {
    if visible_max <= visible_min {
        return;
    }

    let target_size = size_axis.target;
    let target_origin = snap_device_pixel(axis.target - target_size / 2.0, scale_factor);
    let target_size_device = snap_device_pixel(target_size, scale_factor).max(1.0);
    let target_end = target_origin + target_size_device;
    if target_end <= visible_min || target_origin >= visible_max {
        return;
    }

    let current_size = size_axis.current;
    let current_origin = snap_device_pixel(axis.current - current_size / 2.0, scale_factor);
    let current_size_device = snap_device_pixel(current_size, scale_factor).max(1.0);

    let mut min_origin = if target_origin >= visible_min {
        visible_min
    } else {
        target_origin
            .min(target_end - current_size_device)
            .max(visible_min + 1.0 - current_size_device)
    };
    let mut max_origin = if target_end <= visible_max {
        visible_max - current_size_device
    } else {
        (target_end - current_size_device)
            .max(target_origin)
            .min(visible_max - 1.0)
    };

    if min_origin > max_origin {
        min_origin = visible_min + 1.0 - current_size_device;
        max_origin = visible_max - 1.0;
    }

    let clamped_origin = current_origin.clamp(min_origin, max_origin);
    if clamped_origin == current_origin {
        return;
    }

    let is_visible = |center: f32, size: f32| {
        let origin = snap_device_pixel(center - size / 2.0, scale_factor);
        let size_device = snap_device_pixel(size, scale_factor).max(1.0);
        origin + size_device > visible_min && origin < visible_max
    };

    let desired_center = clamped_origin / scale_factor + current_size / 2.0;
    let monotonic_center =
        desired_center.clamp(axis.current.min(axis.target), axis.current.max(axis.target));
    if is_visible(monotonic_center, current_size) {
        if (monotonic_center - axis.current).abs() > f32::EPSILON {
            axis.set_current(monotonic_center);
        }
        return;
    }

    // Advance the animating size toward target instead of pushing center past target, which
    // would otherwise bounce backwards on later frames while size rounds across device pixels.
    if size_axis.target != size_axis.current && is_visible(monotonic_center, size_axis.target) {
        let new_size = minimal_monotonic_value(size_axis.current, size_axis.target, |size| {
            is_visible(monotonic_center, size)
        });
        if (monotonic_center - axis.current).abs() > f32::EPSILON {
            axis.set_current(monotonic_center);
        }
        if (new_size - size_axis.current).abs() > f32::EPSILON {
            size_axis.set_current(new_size);
        }
        return;
    }

    if (desired_center - axis.current).abs() > f32::EPSILON {
        axis.set_current(desired_center);
    }
}

#[derive(Clone)]
enum AnimationMode {
    Trail([Corner; 4]),
    Rectangle(RectangleAnimation),
}

impl AnimationMode {
    fn new(trail: bool) -> Self {
        const RELATIVE_POSITIONS: [AnimationPoint; 4] = [
            AnimationPoint { x: -0.5, y: -0.5 },
            AnimationPoint { x: 0.5, y: -0.5 },
            AnimationPoint { x: 0.5, y: 0.5 },
            AnimationPoint { x: -0.5, y: 0.5 },
        ];

        if trail {
            Self::Trail(RELATIVE_POSITIONS.map(Corner::new))
        } else {
            Self::Rectangle(RectangleAnimation::default())
        }
    }

    fn is_trail(&self) -> bool {
        matches!(self, Self::Trail(_))
    }

    fn snap(&mut self, geometry: CursorGeometry) {
        match self {
            Self::Trail(corners) => {
                for corner in corners {
                    corner.snap(geometry);
                }
            }
            Self::Rectangle(rectangle) => rectangle.snap(geometry),
        }
    }

    fn translate(&mut self, delta: AnimationPoint) {
        match self {
            Self::Trail(corners) => {
                for corner in corners {
                    corner.current_position = corner.current_position + delta;
                    corner.target_position = corner.target_position + delta;
                }
            }
            Self::Rectangle(rectangle) => rectangle.translate(delta),
        }
    }

    fn retarget(&mut self, geometry: CursorGeometry) {
        match self {
            Self::Trail(corners) => {
                let mut aligned_corners: [(usize, f32); 4] = std::array::from_fn(|index| {
                    (index, corners[index].direction_alignment(geometry))
                });
                aligned_corners.sort_by(|left, right| left.1.total_cmp(&right.1));
                let mut ranks = [0; 4];
                for (rank, (index, _)) in aligned_corners.into_iter().enumerate() {
                    ranks[index] = rank;
                }
                for (index, corner) in corners.iter_mut().enumerate() {
                    corner.retarget(geometry, ranks[index]);
                }
            }
            Self::Rectangle(rectangle) => rectangle.retarget(geometry),
        }
    }

    fn advance(&mut self, elapsed_seconds: f32, target_geometry: Option<CursorGeometry>) -> bool {
        match self {
            Self::Trail(corners) => {
                let max_trail_distance = target_geometry
                    .map(|geometry| geometry.width.max(geometry.height) * MAX_TRAIL_DISTANCE_FACTOR)
                    .unwrap_or_default();
                corners.iter_mut().fold(false, |active, corner| {
                    corner.update(elapsed_seconds, max_trail_distance) || active
                })
            }
            Self::Rectangle(rectangle) => rectangle.advance(elapsed_seconds),
        }
    }

    fn constrain(&mut self, viewport: CursorViewport, occluders: &Occluders) {
        if let Self::Rectangle(rectangle) = self {
            rectangle.constrain(viewport, occluders);
        }
    }

    fn is_active(&self) -> bool {
        match self {
            Self::Trail(corners) => corners.iter().any(|corner| {
                corner.horizontal_animation.position.abs() > CORNER_ACTIVE_DISTANCE
                    || corner.vertical_animation.position.abs() > CORNER_ACTIVE_DISTANCE
            }),
            Self::Rectangle(rectangle) => rectangle.is_active(),
        }
    }

    fn animated_cursor(&self) -> AnimatedCursor {
        match self {
            Self::Trail(corners) => {
                AnimatedCursor::Trail(corners.map(|corner| {
                    point(px(corner.current_position.x), px(corner.current_position.y))
                }))
            }
            Self::Rectangle(rectangle) => AnimatedCursor::Rectangle(rectangle.current_bounds()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct CursorAnimationState {
    mode: AnimationMode,
    target_geometry: Option<CursorGeometry>,
    last_logical_position: Option<LogicalCursorPosition>,
    last_viewport: Option<CursorViewport>,
    last_frame_at: Option<Instant>,
    active: bool,
}

#[derive(Default)]
pub(crate) struct CursorAnimationStates {
    states: HashMap<usize, CursorAnimationState>,
    newest_selection_id: Option<usize>,
    newest_state: Option<CursorAnimationState>,
}

impl CursorAnimationStates {
    pub(crate) fn reconcile_newest_selection(&mut self, newest_selection_id: Option<usize>) {
        // Mouse selection begins with a fresh pending selection id. Seed that id from an
        // independent snapshot of the previous newest cursor's geometry and velocity. The
        // snapshot survives selection replacement and visibility filtering, so click animation
        // does not depend on whether a render-time SelectionLayout happens to compare equal to
        // the pending selection.
        if let Some(newest_selection_id) = newest_selection_id
            && self.newest_selection_id != Some(newest_selection_id)
            && !self.states.contains_key(&newest_selection_id)
        {
            let inherited_state = self
                .newest_selection_id
                .and_then(|selection_id| self.states.get(&selection_id).cloned())
                .or_else(|| self.newest_state.clone());
            if let Some(state) = inherited_state {
                self.states.insert(newest_selection_id, state);
            }
        }

        self.newest_selection_id = newest_selection_id;
    }

    pub(crate) fn capture_newest_state(&mut self) {
        if let Some(newest_selection_id) = self.newest_selection_id
            && let Some(state) = self.states.get(&newest_selection_id)
        {
            self.newest_state = Some(state.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        selection_id: usize,
        logical_position: LogicalCursorPosition,
        target_bounds: Bounds<Pixels>,
        viewport: CursorViewport,
        occluders: &Occluders,
        trail: bool,
        now: Instant,
    ) -> Option<AnimatedCursor> {
        self.states.entry(selection_id).or_default().update(
            logical_position,
            target_bounds,
            viewport,
            occluders,
            trail,
            now,
        )
    }

    pub(crate) fn remove(&mut self, selection_id: usize) {
        self.states.remove(&selection_id);
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.states.retain(|selection_id, _| keep(*selection_id));
    }

    pub(crate) fn clear(&mut self) {
        self.states.clear();
        self.newest_selection_id = None;
        self.newest_state = None;
    }

    #[cfg(test)]
    pub(crate) fn has_active_animation(&self) -> bool {
        self.states.values().any(|state| state.active)
    }
}

impl Default for CursorAnimationState {
    fn default() -> Self {
        Self {
            mode: AnimationMode::new(true),
            target_geometry: None,
            last_logical_position: None,
            last_viewport: None,
            last_frame_at: None,
            active: false,
        }
    }
}

impl CursorAnimationState {
    pub(crate) fn update(
        &mut self,
        logical_position: LogicalCursorPosition,
        target_bounds: Bounds<Pixels>,
        viewport: CursorViewport,
        occluders: &Occluders,
        trail: bool,
        now: Instant,
    ) -> Option<AnimatedCursor> {
        let target_geometry = CursorGeometry::from_bounds(target_bounds);
        if !target_geometry.is_finite() || !viewport.is_finite() {
            self.reset();
            return None;
        }

        if self.mode.is_trail() != trail {
            self.mode = AnimationMode::new(trail);
            if let Some(previous_geometry) = self.target_geometry
                && !self.active
            {
                self.mode.snap(previous_geometry);
            } else {
                self.snap(logical_position, target_geometry, viewport, now);
                return None;
            }
        }

        let Some(mut previous_geometry) = self.target_geometry else {
            self.snap(logical_position, target_geometry, viewport, now);
            return None;
        };
        let Some(previous_viewport) = self.last_viewport else {
            self.snap(logical_position, target_geometry, viewport, now);
            return None;
        };

        let logical_position_changed = self.last_logical_position != Some(logical_position);
        let viewport_changed = previous_viewport != viewport;

        if viewport_changed {
            if !previous_viewport.has_same_layout(viewport) {
                self.snap(logical_position, target_geometry, viewport, now);
                return None;
            }

            self.translate(AnimationPoint {
                x: (previous_viewport.scroll_pixel_position.x - viewport.scroll_pixel_position.x)
                    as f32,
                y: (previous_viewport.scroll_pixel_position.y - viewport.scroll_pixel_position.y)
                    as f32,
            });
            if let Some(target_geometry) = self.target_geometry {
                previous_geometry = target_geometry;
            }
        }

        let target_origin_changed = !previous_geometry.has_same_origin(target_geometry);
        let geometry_size_changed = !previous_geometry.has_same_size(target_geometry);
        let geometry_changed = target_origin_changed || geometry_size_changed;

        if !logical_position_changed && geometry_changed {
            self.snap(logical_position, target_geometry, viewport, now);
            return None;
        }

        self.last_logical_position = Some(logical_position);
        self.last_viewport = Some(viewport);
        self.target_geometry = Some(target_geometry);

        let retargeted = logical_position_changed && geometry_changed;
        if retargeted || self.active {
            let elapsed = if self.active {
                self.elapsed_since_last_frame(now)
            } else {
                Duration::ZERO
            };
            if retargeted {
                self.mode.retarget(target_geometry);
            }
            self.mode.constrain(viewport, occluders);
            self.advance(elapsed, viewport, occluders);
            self.last_frame_at = Some(now);
        }

        self.active.then(|| self.mode.animated_cursor())
    }

    fn translate(&mut self, delta: AnimationPoint) {
        self.mode.translate(delta);
        if let Some(target_geometry) = &mut self.target_geometry {
            target_geometry.origin = target_geometry.origin + delta;
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn snap(
        &mut self,
        logical_position: LogicalCursorPosition,
        geometry: CursorGeometry,
        viewport: CursorViewport,
        now: Instant,
    ) {
        self.mode.snap(geometry);
        self.target_geometry = Some(geometry);
        self.last_logical_position = Some(logical_position);
        self.last_viewport = Some(viewport);
        self.last_frame_at = Some(now);
        self.active = false;
    }

    fn elapsed_since_last_frame(&self, now: Instant) -> Duration {
        self.last_frame_at
            .and_then(|last_frame_at| now.checked_duration_since(last_frame_at))
            .unwrap_or_default()
            .min(MAX_FRAME_DURATION)
    }

    fn advance(&mut self, elapsed: Duration, viewport: CursorViewport, occluders: &Occluders) {
        let elapsed_seconds = elapsed.as_secs_f32();
        self.active = self.mode.advance(elapsed_seconds, self.target_geometry);
        if self.active {
            self.mode.constrain(viewport, occluders);
            self.active = self.mode.is_active();
        }

        if !self.active
            && let Some(target_geometry) = self.target_geometry
        {
            self.mode.snap(target_geometry);
        }
    }
}

fn nearly_equal(left: f32, right: f32) -> bool {
    (left - right).abs() <= GEOMETRY_EPSILON
}

pub(crate) fn animated_corners_overlap_target(
    target_bounds: Bounds<Pixels>,
    corners: &[Point<Pixels>; 4],
) -> bool {
    let min_x = corners
        .iter()
        .map(|p| p.x)
        .min()
        .expect("the corners argument is a 4 item array, which should always have an x min");
    let max_x = corners
        .iter()
        .map(|p| p.x)
        .max()
        .expect("the corners argument is a 4 item array, which should always have an x max");
    let min_y = corners
        .iter()
        .map(|p| p.y)
        .min()
        .expect("the corners argument is a 4 item array, which should always have an y min");
    let max_y = corners
        .iter()
        .map(|p| p.y)
        .max()
        .expect("the corners argument is a 4 item array, which should always have an x max");
    let animated_bounds = Bounds::from_corners(point(min_x, min_y), point(max_x, max_y));

    animated_bounds.intersects(&target_bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    impl CursorAnimationState {
        fn corners(&self) -> &[Corner; 4] {
            match &self.mode {
                AnimationMode::Trail(corners) => corners,
                AnimationMode::Rectangle(_) => panic!("expected trail animation mode"),
            }
        }

        fn update_trail(
            &mut self,
            logical_position: LogicalCursorPosition,
            target_bounds: Bounds<Pixels>,
            viewport: CursorViewport,
            now: Instant,
        ) -> Option<[Point<Pixels>; 4]> {
            self.update(
                logical_position,
                target_bounds,
                viewport,
                &Occluders::default(),
                true,
                now,
            )
            .map(|cursor| match cursor {
                AnimatedCursor::Trail(corners) => corners,
                AnimatedCursor::Rectangle(_) => panic!("expected trail cursor"),
            })
        }
    }

    fn bounds(x: f32, y: f32) -> Bounds<Pixels> {
        bounds_with_width(x, y, 2.0)
    }

    fn bounds_with_width(x: f32, y: f32, width: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(20.0)),
        }
    }

    fn viewport(scroll_y: f64) -> CursorViewport {
        let text_bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(800.0), px(600.0)),
        };
        CursorViewport::new(
            point(px(0.0), px(0.0)),
            text_bounds,
            text_bounds,
            point(0.0, scroll_y),
            point(0.0, scroll_y * 20.0),
            px(20.0),
            px(8.0),
            1.0,
        )
    }

    fn logical_position(row: u32, column: u32) -> LogicalCursorPosition {
        LogicalCursorPosition { row, column }
    }

    fn assert_converges_to(
        state: &mut CursorAnimationState,
        logical_position: LogicalCursorPosition,
        target_bounds: Bounds<Pixels>,
        viewport: CursorViewport,
        now: Instant,
    ) {
        for frame in 1..30 {
            state.update_trail(
                logical_position,
                target_bounds,
                viewport,
                now + Duration::from_millis(frame * 16),
            );
        }

        assert!(!state.active);
        let target_geometry = CursorGeometry::from_bounds(target_bounds);
        assert_eq!(
            state.corners().map(|corner| corner.current_position),
            state
                .corners()
                .map(|corner| corner.destination(target_geometry))
        );
    }

    #[test]
    fn spring_converges() {
        let mut spring = DampedSpringAnimation {
            position: 100.0,
            velocity: 0.0,
        };

        for _ in 0..60 {
            spring.update(1.0 / 120.0, 0.1);
        }

        assert_eq!(spring.position, 0.0);
        assert_eq!(spring.velocity, 0.0);
    }

    #[test]
    fn first_position_snaps_and_reset_forgets_it() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        assert!(
            state
                .update_trail(
                    logical_position(1, 1),
                    bounds(10.0, 20.0),
                    viewport(0.0),
                    now,
                )
                .is_none()
        );
        assert!(!state.active);
        assert_eq!(state.corners()[0].current_position.x, 10.0);

        state.reset();
        assert!(state.target_geometry.is_none());
        assert!(state.last_logical_position.is_none());
    }

    #[test]
    fn mid_flight_retarget_starts_from_current_geometry() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(
            logical_position(0, 10),
            bounds(100.0, 0.0),
            viewport(0.0),
            now,
        );
        state.update_trail(
            logical_position(0, 10),
            bounds(100.0, 0.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );
        let position_before_retarget = state.corners().map(|corner| corner.current_position);

        state.update_trail(
            logical_position(0, 20),
            bounds(200.0, 0.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );
        assert_eq!(
            state.corners().map(|corner| corner.current_position),
            position_before_retarget
        );

        for frame in 2..30 {
            state.update_trail(
                logical_position(0, 20),
                bounds(200.0, 0.0),
                viewport(0.0),
                now + Duration::from_millis(frame * 16),
            );
        }
        assert!(!state.active);
        assert_eq!(state.corners()[0].current_position.x, 200.0);
    }

    #[test]
    fn short_horizontal_movement_uses_short_duration() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(logical_position(0, 1), bounds(4.0, 0.0), viewport(0.0), now);

        assert!((state.corners()[0].animation_length - 0.05).abs() < f32::EPSILON);
        assert!((state.corners()[3].animation_length - 0.045).abs() < f32::EPSILON);
        assert!((state.corners()[1].animation_length - 0.02).abs() < f32::EPSILON);
        assert!((state.corners()[2].animation_length - 0.02).abs() < f32::EPSILON);
    }

    #[test]
    fn short_mid_flight_retarget_preserves_momentum() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(logical_position(0, 1), bounds(4.0, 0.0), viewport(0.0), now);
        state.update_trail(
            logical_position(0, 1),
            bounds(4.0, 0.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );
        let velocity_before_retarget = state.corners()[0].horizontal_animation.velocity;
        assert_ne!(velocity_before_retarget, 0.0);

        state.update_trail(
            logical_position(0, 2),
            bounds(8.0, 0.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );

        assert_eq!(
            state.corners()[0].horizontal_animation.velocity,
            velocity_before_retarget
        );
    }

    #[test]
    fn movement_after_idle_starts_from_previous_geometry() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);

        let corners = state
            .update_trail(
                logical_position(0, 1),
                bounds(4.0, 0.0),
                viewport(0.0),
                now + Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(corners[0].x, px(0.0));

        let corners = state
            .update_trail(
                logical_position(0, 1),
                bounds(4.0, 0.0),
                viewport(0.0),
                now + Duration::from_secs(5) + Duration::from_millis(16),
            )
            .unwrap();
        assert!(corners[0].x > px(0.0));
        assert!(corners[0].x < px(4.0));
    }

    #[test]
    fn moving_to_a_wider_cursor_animates_and_converges() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 8.0),
            viewport(0.0),
            now,
        );

        assert!(
            state
                .update_trail(
                    logical_position(0, 1),
                    bounds_with_width(8.0, 0.0, 16.0),
                    viewport(0.0),
                    now,
                )
                .is_some()
        );
        assert!(state.active);

        assert_converges_to(
            &mut state,
            logical_position(0, 1),
            bounds_with_width(8.0, 0.0, 16.0),
            viewport(0.0),
            now,
        );
    }

    #[test]
    fn moving_to_a_narrower_cursor_animates_and_converges() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 16.0),
            viewport(0.0),
            now,
        );

        assert!(
            state
                .update_trail(
                    logical_position(0, 1),
                    bounds_with_width(16.0, 0.0, 8.0),
                    viewport(0.0),
                    now,
                )
                .is_some()
        );
        assert!(state.active);

        assert_converges_to(
            &mut state,
            logical_position(0, 1),
            bounds_with_width(16.0, 0.0, 8.0),
            viewport(0.0),
            now,
        );
    }

    #[test]
    fn one_cell_movement_overlaps_target_only_after_advancing() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        let target = bounds_with_width(8.0, 0.0, 8.0);
        state.update_trail(
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 8.0),
            viewport(0.0),
            now,
        );

        let corners = state
            .update_trail(logical_position(0, 1), target, viewport(0.0), now)
            .unwrap();
        assert!(!animated_corners_overlap_target(target, &corners));

        let corners = state
            .update_trail(
                logical_position(0, 1),
                target,
                viewport(0.0),
                now + Duration::from_millis(16),
            )
            .unwrap();
        assert!(animated_corners_overlap_target(target, &corners));

        let mut vertical_state = CursorAnimationState::default();
        let vertical_target = bounds_with_width(0.0, 20.0, 8.0);
        vertical_state.update_trail(
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 8.0),
            viewport(0.0),
            now,
        );
        let corners = vertical_state
            .update_trail(logical_position(1, 0), vertical_target, viewport(0.0), now)
            .unwrap();
        assert!(!animated_corners_overlap_target(vertical_target, &corners));

        let corners = vertical_state
            .update_trail(
                logical_position(1, 0),
                vertical_target,
                viewport(0.0),
                now + Duration::from_millis(16),
            )
            .unwrap();
        assert!(animated_corners_overlap_target(vertical_target, &corners));
    }

    #[test]
    fn geometry_change_without_logical_movement_snaps() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 8.0),
            viewport(0.0),
            now,
        );

        assert!(
            state
                .update_trail(
                    logical_position(0, 0),
                    bounds_with_width(4.0, 0.0, 16.0),
                    viewport(0.0),
                    now + Duration::from_millis(16),
                )
                .is_none()
        );
        assert!(!state.active);
        assert_eq!(state.corners()[0].current_position.x, 4.0);
        assert_eq!(state.corners()[1].current_position.x, 20.0);
    }

    #[test]
    fn long_movement_ranks_leading_corners_ahead_of_trailing_corners() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(
            logical_position(0, 20),
            bounds(100.0, 0.0),
            viewport(0.0),
            now,
        );

        assert!(state.corners()[1].animation_length < state.corners()[0].animation_length);
        assert!(state.corners()[2].animation_length < state.corners()[3].animation_length);
    }

    #[test]
    fn diagonal_bar_jump_keeps_dimensionally_leading_edge_together() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(
            logical_position(10, 25),
            bounds(200.0, 200.0),
            viewport(0.0),
            now,
        );

        assert!(
            (state.corners()[1].animation_length - SNAP_ANIMATION_LENGTH_SECONDS).abs()
                < f32::EPSILON
        );
        assert!(
            (state.corners()[2].animation_length - SNAP_ANIMATION_LENGTH_SECONDS).abs()
                < f32::EPSILON
        );
        assert!(state.corners()[0].animation_length > SNAP_ANIMATION_LENGTH_SECONDS);
        assert!(state.corners()[3].animation_length > SNAP_ANIMATION_LENGTH_SECONDS);

        state.update_trail(
            logical_position(10, 25),
            bounds(200.0, 200.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );
        let leading_edge_height =
            state.corners()[2].current_position.y - state.corners()[1].current_position.y;
        assert!((leading_edge_height - 20.0).abs() < GEOMETRY_EPSILON);
    }

    #[test]
    fn moving_down_while_the_viewport_scrolls_starts_animation() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);

        assert!(
            state
                .update_trail(logical_position(1, 0), bounds(0.0, 0.0), viewport(1.0), now,)
                .is_some()
        );
        assert!(state.active);
    }

    #[test]
    fn moving_up_while_the_viewport_scrolls_starts_animation() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(1, 0), bounds(0.0, 0.0), viewport(1.0), now);

        assert!(
            state
                .update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now,)
                .is_some()
        );
        assert!(state.active);
    }

    #[test]
    fn scrolling_during_animation_preserves_motion_and_velocity() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
        state.update_trail(
            logical_position(0, 10),
            bounds(100.0, 0.0),
            viewport(0.0),
            now,
        );
        state.update_trail(
            logical_position(0, 10),
            bounds(100.0, 0.0),
            viewport(0.0),
            now + Duration::from_millis(16),
        );
        assert!(state.active);
        let positions_before_scroll = state.corners().map(|corner| corner.current_position);
        let velocities_before_scroll = state.corners().map(|corner| {
            (
                corner.horizontal_animation.velocity,
                corner.vertical_animation.velocity,
            )
        });

        assert!(
            state
                .update_trail(
                    logical_position(0, 10),
                    bounds(100.0, -20.0),
                    viewport(1.0),
                    now + Duration::from_millis(16),
                )
                .is_some()
        );
        assert!(state.active);
        assert_eq!(
            state.corners().map(|corner| corner.current_position),
            positions_before_scroll.map(|position| AnimationPoint {
                x: position.x,
                y: position.y - 20.0,
            })
        );
        assert_eq!(
            state.corners().map(|corner| (
                corner.horizontal_animation.velocity,
                corner.vertical_animation.velocity,
            )),
            velocities_before_scroll
        );
    }

    #[test]
    fn layout_changes_snap_even_during_animation() {
        let now = Instant::now();

        for changed_viewport in [
            CursorViewport {
                line_height: px(24.0),
                ..viewport(0.0)
            },
            CursorViewport {
                text_bounds: Bounds {
                    origin: point(px(0.0), px(0.0)),
                    size: size(px(700.0), px(500.0)),
                },
                ..viewport(0.0)
            },
            CursorViewport {
                em_advance: px(10.0),
                ..viewport(0.0)
            },
        ] {
            let mut state = CursorAnimationState::default();
            state.update_trail(logical_position(0, 0), bounds(0.0, 0.0), viewport(0.0), now);
            state.update_trail(
                logical_position(0, 10),
                bounds(100.0, 0.0),
                viewport(0.0),
                now,
            );
            assert!(state.active);

            assert!(
                state
                    .update_trail(
                        logical_position(0, 10),
                        bounds(100.0, 0.0),
                        changed_viewport,
                        now + Duration::from_millis(16),
                    )
                    .is_none()
            );
            assert!(!state.active);
            assert_eq!(state.corners()[0].current_position.x, 100.0);
        }
    }

    #[test]
    fn invalid_or_large_elapsed_time_never_produces_non_finite_values() {
        let mut spring = DampedSpringAnimation {
            position: 100.0,
            velocity: 10.0,
        };
        spring.update(f32::NAN, 0.1);
        assert!(spring.position.is_finite());
        assert!(spring.velocity.is_finite());

        spring.position = f32::INFINITY;
        spring.velocity = f32::NEG_INFINITY;
        spring.update(1.0, 0.1);
        assert!(spring.position.is_finite());
        assert!(spring.velocity.is_finite());
    }

    #[test]
    fn multiple_cursor_states_animate_independently_and_cleanup() {
        let now = Instant::now();
        let mut states = CursorAnimationStates::default();

        let no_occluders = Occluders::default();

        for (selection_id, x) in [(1, 0.0), (2, 40.0)] {
            assert!(
                states
                    .update(
                        selection_id,
                        logical_position(0, selection_id as u32),
                        bounds(x, 0.0),
                        viewport(0.0),
                        &no_occluders,
                        true,
                        now,
                    )
                    .is_none()
            );
            assert!(
                states
                    .update(
                        selection_id,
                        logical_position(0, selection_id as u32 + 1),
                        bounds(x + 4.0, 0.0),
                        viewport(0.0),
                        &no_occluders,
                        true,
                        now,
                    )
                    .is_some()
            );
        }

        assert_eq!(states.states.len(), 2);
        let second_cursor_before = states
            .states
            .get(&2)
            .unwrap()
            .corners()
            .map(|corner| corner.current_position);

        states.update(
            1,
            logical_position(0, 3),
            bounds(8.0, 0.0),
            viewport(0.0),
            &no_occluders,
            true,
            now + Duration::from_millis(16),
        );

        assert_eq!(
            states
                .states
                .get(&2)
                .unwrap()
                .corners()
                .map(|corner| corner.current_position),
            second_cursor_before
        );

        states.retain(|selection_id| selection_id == 1);
        assert_eq!(states.states.len(), 1);
        assert!(states.states.contains_key(&1));
        states.clear();
        assert!(states.states.is_empty());
    }

    #[test]
    fn replacing_newest_selection_id_preserves_click_animation() {
        let now = Instant::now();
        let mut states = CursorAnimationStates::default();

        let no_occluders = Occluders::default();

        states.reconcile_newest_selection(Some(1));
        assert!(
            states
                .update(
                    1,
                    logical_position(0, 0),
                    bounds(0.0, 0.0),
                    viewport(0.0),
                    &no_occluders,
                    true,
                    now,
                )
                .is_none()
        );

        states.capture_newest_state();
        states.reconcile_newest_selection(Some(2));
        assert!(states.states.contains_key(&1));
        assert!(states.states.contains_key(&2));
        states.retain(|selection_id| selection_id == 2);
        assert!(!states.states.contains_key(&1));
        assert!(
            states
                .update(
                    2,
                    logical_position(4, 8),
                    bounds(80.0, 80.0),
                    viewport(0.0),
                    &no_occluders,
                    true,
                    now,
                )
                .is_some()
        );
    }

    #[test]
    fn adding_cursor_inherits_previous_newest_geometry_without_removing_it() {
        let now = Instant::now();
        let mut states = CursorAnimationStates::default();
        let no_occluders = Occluders::default();

        states.reconcile_newest_selection(Some(1));
        states.update(
            1,
            logical_position(0, 0),
            bounds(0.0, 0.0),
            viewport(0.0),
            &no_occluders,
            true,
            now,
        );

        states.capture_newest_state();
        states.reconcile_newest_selection(Some(2));
        assert!(states.states.contains_key(&1));
        assert!(states.states.contains_key(&2));
        assert!(
            states
                .update(
                    2,
                    logical_position(4, 8),
                    bounds(80.0, 80.0),
                    viewport(0.0),
                    &no_occluders,
                    true,
                    now,
                )
                .is_some()
        );
        assert_eq!(
            states.states.get(&1).unwrap().last_logical_position,
            Some(logical_position(0, 0))
        );
    }

    #[test]
    fn newest_geometry_snapshot_survives_state_visibility_cleanup() {
        let now = Instant::now();
        let mut states = CursorAnimationStates::default();
        let no_occluders = Occluders::default();

        states.reconcile_newest_selection(Some(1));
        states.update(
            1,
            logical_position(0, 0),
            bounds(0.0, 0.0),
            viewport(0.0),
            &no_occluders,
            true,
            now,
        );
        states.capture_newest_state();
        states.retain(|_| false);
        assert!(states.states.is_empty());

        states.reconcile_newest_selection(Some(2));
        assert!(states.states.contains_key(&2));
        assert!(
            states
                .update(
                    2,
                    logical_position(4, 8),
                    bounds(80.0, 80.0),
                    viewport(0.0),
                    &no_occluders,
                    true,
                    now,
                )
                .is_some()
        );
    }

    fn rectangle(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    struct NoTrailHarness {
        state: CursorAnimationState,
        viewport: CursorViewport,
        now: Instant,
        logical_position: LogicalCursorPosition,
        target: Bounds<Pixels>,
        occluders: Vec<Bounds<Pixels>>,
    }

    impl NoTrailHarness {
        fn new(
            viewport_size: (f32, f32),
            line_height: f32,
            scale_factor: f32,
            start_position: LogicalCursorPosition,
            start_bounds: Bounds<Pixels>,
        ) -> Self {
            let text_bounds = rectangle(0.0, 0.0, viewport_size.0, viewport_size.1);
            let viewport = CursorViewport::new(
                point(px(0.0), px(0.0)),
                text_bounds,
                text_bounds,
                point(0.0, 0.0),
                point(0.0, 0.0),
                px(line_height),
                px(8.0),
                scale_factor,
            );
            let now = Instant::now();
            let mut state = CursorAnimationState::default();
            assert!(
                state
                    .update(
                        start_position,
                        start_bounds,
                        viewport,
                        &Occluders::default(),
                        false,
                        now,
                    )
                    .is_none()
            );
            Self {
                state,
                viewport,
                now,
                logical_position: start_position,
                target: start_bounds,
                occluders: Vec::new(),
            }
        }

        fn set_scroll(&mut self, scroll_x: f64, scroll_y: f64) {
            self.viewport.scroll_pixel_position = point(scroll_x, scroll_y);
            self.viewport.scroll_position = point(
                scroll_x / f64::from(self.viewport.em_advance),
                scroll_y / f64::from(self.viewport.line_height),
            );
        }

        fn move_to(
            &mut self,
            logical_position: LogicalCursorPosition,
            target: Bounds<Pixels>,
            elapsed_millis: u64,
        ) -> Option<Bounds<Pixels>> {
            self.now += Duration::from_millis(elapsed_millis);
            self.logical_position = logical_position;
            self.target = target;
            let prepared = Occluders::new(
                self.viewport.visible_bounds,
                &self.occluders,
                self.viewport.scale_factor,
            );
            self.state
                .update(
                    logical_position,
                    target,
                    self.viewport,
                    &prepared,
                    false,
                    self.now,
                )
                .map(|cursor| match cursor {
                    AnimatedCursor::Rectangle(bounds) => bounds,
                    AnimatedCursor::Trail(_) => panic!("expected rectangle cursor"),
                })
        }

        fn tick(&mut self, elapsed_millis: u64) -> Option<Bounds<Pixels>> {
            self.move_to(self.logical_position, self.target, elapsed_millis)
        }

        fn assert_not_covered(&self, bounds: Bounds<Pixels>, context: &str) {
            let scale_factor = self.viewport.scale_factor;
            let visible_device = DeviceRect::from_edges(self.viewport.visible_bounds, scale_factor);
            let occluder_rects: Vec<DeviceRect> = self
                .occluders
                .iter()
                .map(|occluder| {
                    DeviceRect::from_edges(*occluder, scale_factor).intersect(visible_device)
                })
                .filter(|rect| !rect.is_empty())
                .collect();
            let count_exposed = |rect: DeviceRect| -> (usize, usize, usize) {
                let full_total = rect.area().round() as usize;
                let clipped = rect.intersect(visible_device);
                if clipped.is_empty() {
                    return (0, 0, full_total);
                }
                let clipped_total = clipped.area().round() as usize;
                let mut exposed = 0;
                for pixel_y in clipped.top as i32..clipped.bottom as i32 {
                    let sample_y = pixel_y as f32 + 0.5;
                    for pixel_x in clipped.left as i32..clipped.right as i32 {
                        let sample_x = pixel_x as f32 + 0.5;
                        if !occluder_rects.iter().any(|occluder| {
                            sample_x >= occluder.left
                                && sample_x <= occluder.right
                                && sample_y >= occluder.top
                                && sample_y <= occluder.bottom
                        }) {
                            exposed += 1;
                        }
                    }
                }
                (exposed, clipped_total, full_total)
            };

            let device_bounds =
                DeviceRect::from_geometry(CursorGeometry::from_bounds(bounds), scale_factor);
            let (exposed, clipped_total, full_total) = count_exposed(device_bounds);
            assert!(
                clipped_total > 0,
                "{context}: cursor {device_bounds:?} outside visible bounds {visible_device:?}"
            );
            let (target_exposed, target_clipped_total, target_full_total) = count_exposed(
                DeviceRect::from_geometry(CursorGeometry::from_bounds(self.target), scale_factor),
            );
            if target_clipped_total == target_full_total
                && target_full_total > 0
                && target_exposed * 2 >= target_full_total
            {
                assert!(
                    exposed * 2 >= full_total,
                    "{context}: cursor {device_bounds:?} mostly hidden ({exposed}/{full_total} px exposed) behind {occluder_rects:?}"
                );
            } else if target_clipped_total > 0 && target_exposed * 2 >= target_clipped_total {
                assert!(
                    exposed * 2 >= clipped_total,
                    "{context}: cursor {device_bounds:?} mostly hidden ({exposed}/{clipped_total} visible px exposed) behind {occluder_rects:?}"
                );
            } else {
                assert!(
                    exposed > 0,
                    "{context}: visible cursor {device_bounds:?} covered by {occluder_rects:?}"
                );
            }
        }

        fn assert_animates_uncovered(&mut self, step_millis: u64, context: &str) {
            let mut saw_tick = false;
            for step in 1..=40 {
                if let Some(frame) = self.tick(step_millis) {
                    saw_tick = true;
                    self.assert_not_covered(frame, &format!("{context} step {step}"));
                } else {
                    break;
                }
            }
            assert!(saw_tick, "{context}: expected post-move animation ticks");
            assert!(!self.state.active, "{context}: animation did not settle");
        }
    }

    #[test]
    fn no_trail_glides_rigidly_and_handles_width_changes() {
        // Long jump ignores max_trail_distance and preserves exact bar size monotonically.
        let mut harness = NoTrailHarness::new(
            (3800.0, 600.0),
            8.0,
            1.0,
            logical_position(0, 0),
            rectangle(4.0, 0.0, 2.0, 8.0),
        );
        let first_frame = harness
            .move_to(
                logical_position(0, 100),
                rectangle(2404.0, 0.0, 2.0, 8.0),
                0,
            )
            .expect("long jump should animate");
        assert_eq!(first_frame, rectangle(4.0, 0.0, 2.0, 8.0));
        let mut previous_x = first_frame.origin.x;
        let mut saw_tick = false;
        for _ in 0..30 {
            if let Some(frame) = harness.tick(16) {
                saw_tick = true;
                assert_eq!(frame.size, size(px(2.0), px(8.0)));
                assert!(frame.origin.x >= previous_x && frame.right() <= px(3800.0));
                previous_x = frame.origin.x;
            }
        }
        assert!(saw_tick && previous_x > first_frame.origin.x);
        assert!(!harness.state.active);

        // Repeated sub-epsilon shifts on an unchanged axis stay synced with target geometry.
        let mut sync_harness = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds_with_width(10.0, 0.0, 8.0),
        );
        for step in 1..=5_u32 {
            let x = 10.0 + step as f32 * 0.006;
            sync_harness.move_to(
                logical_position(step, 0),
                bounds_with_width(x, step as f32 * 20.0, 8.0),
                16,
            );
            let AnimationMode::Rectangle(rect) = &sync_harness.state.mode else {
                panic!("expected rectangle mode");
            };
            assert!(
                (rect.target_geometry().origin.x - x).abs() < 1e-5,
                "step {step}: sub-epsilon x drifted: got {}, expected {x}",
                rect.target_geometry().origin.x
            );
        }

        // Width change (8 -> 16) on horizontal jump never inverts.
        let mut harness = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds_with_width(0.0, 0.0, 8.0),
        );
        harness
            .move_to(
                logical_position(0, 16),
                bounds_with_width(128.0, 0.0, 16.0),
                0,
            )
            .expect("should animate");
        let mut saw_tick = false;
        for _ in 0..10 {
            if let Some(frame) = harness.tick(16) {
                saw_tick = true;
                assert!(
                    frame.size.width >= px(8.0) - px(GEOMETRY_EPSILON)
                        && frame.size.width <= px(16.0) + px(GEOMETRY_EPSILON)
                );
            }
        }
        assert!(saw_tick);

        // Size retargeting (width on short horizontal moves and height on vertical/resize moves)
        // approaches the new size monotonically without overshooting or undershooting.
        for (start, mid, final_size, retarget_ms, test_height) in [
            (8.0_f32, 16.0, 8.0, 16_u64, false),
            (32.0, 8.0, 16.0, 32, false),
            (32.0, 8.0, 16.0, 28, false),
            (8.0, 32.0, 24.0, 28, false),
            (32.0, 8.0, 16.0, 28, true),
        ] {
            let make_rect = |x: f32, dimension: f32| {
                if test_height {
                    rectangle(x, 0.0, 8.0, dimension)
                } else {
                    bounds_with_width(x, 0.0, dimension)
                }
            };
            let measure = |bounds: Bounds<Pixels>| {
                if test_height {
                    bounds.size.height
                } else {
                    bounds.size.width
                }
            };
            let mut harness = NoTrailHarness::new(
                (800.0, 600.0),
                20.0,
                1.0,
                logical_position(0, 0),
                make_rect(0.0, start),
            );
            harness
                .move_to(logical_position(0, 1), make_rect(32.0, mid), 0)
                .expect("should animate");
            let mut previous = measure(harness.tick(retarget_ms).unwrap());
            harness
                .move_to(logical_position(0, 2), make_rect(40.0, final_size), 0)
                .expect("should animate");
            let growing = px(final_size) >= previous;
            let (min_bound, max_bound) = if growing {
                (previous, px(final_size))
            } else {
                (px(final_size), previous)
            };
            let mut saw_tick = false;
            for _ in 0..10 {
                if let Some(frame) = harness.tick(16) {
                    saw_tick = true;
                    let current = measure(frame);
                    let monotonic = if growing {
                        current >= previous - px(GEOMETRY_EPSILON)
                    } else {
                        current <= previous + px(GEOMETRY_EPSILON)
                    };
                    assert!(
                        monotonic
                            && current >= min_bound - px(GEOMETRY_EPSILON)
                            && current <= max_bound + px(GEOMETRY_EPSILON),
                        "size overshot ({start} -> {mid} -> {final_size} at {retarget_ms}ms, height={test_height}): prev={previous:?}, cur={current:?}"
                    );
                    previous = current;
                }
            }
            assert!(saw_tick);
        }
    }

    #[test]
    fn no_trail_retargeting_one_axis_preserves_other_axis_trajectory() {
        let mut baseline = NoTrailHarness::new(
            (800.0, 800.0),
            23.0,
            1.0,
            logical_position(0, 2),
            rectangle(16.0, 0.0, 2.0, 23.0),
        );
        baseline
            .move_to(
                logical_position(26, 2),
                rectangle(16.0, 598.0, 2.0, 23.0),
                0,
            )
            .expect("should animate");
        let baseline_y_positions = [
            baseline.tick(33).unwrap().origin.y,
            baseline.tick(33).unwrap().origin.y,
            baseline.tick(33).unwrap().origin.y,
        ];

        for horizontal_offset in [16.0_f32, 17.0, 200.0] {
            for single_call_elapsed in [false, true] {
                let mut harness = NoTrailHarness::new(
                    (800.0, 800.0),
                    23.0,
                    1.0,
                    logical_position(0, 2),
                    rectangle(16.0, 0.0, 2.0, 23.0),
                );
                harness
                    .move_to(
                        logical_position(26, 2),
                        rectangle(16.0, 598.0, 2.0, 23.0),
                        0,
                    )
                    .expect("should animate");
                if single_call_elapsed {
                    let retargeted = harness
                        .move_to(
                            logical_position(26, 4),
                            rectangle(16.0 + horizontal_offset, 598.0, 2.0, 23.0),
                            33,
                        )
                        .expect("should animate");
                    assert_eq!(
                        retargeted.origin.y, baseline_y_positions[0],
                        "single-call retarget horizontal_offset={horizontal_offset}"
                    );
                } else {
                    assert_eq!(harness.tick(33).unwrap().origin.y, baseline_y_positions[0]);
                    harness
                        .move_to(
                            logical_position(26, 4),
                            rectangle(16.0 + horizontal_offset, 598.0, 2.0, 23.0),
                            0,
                        )
                        .expect("should animate");
                }
                assert_eq!(
                    harness.tick(33).unwrap().origin.y,
                    baseline_y_positions[1],
                    "horizontal_offset={horizontal_offset} single_call={single_call_elapsed}"
                );
                assert_eq!(
                    harness.tick(33).unwrap().origin.y,
                    baseline_y_positions[2],
                    "horizontal_offset={horizontal_offset} single_call={single_call_elapsed}"
                );
            }
        }

        // Symmetric case: retargeting Y mid-flight preserves an active short-duration X trajectory.
        let mut x_baseline = NoTrailHarness::new(
            (800.0, 800.0),
            23.0,
            1.0,
            logical_position(0, 2),
            rectangle(16.0, 0.0, 2.0, 23.0),
        );
        x_baseline
            .move_to(logical_position(0, 8), rectangle(64.0, 0.0, 2.0, 23.0), 0)
            .expect("should animate");
        let baseline_x_positions = [
            x_baseline.tick(16).unwrap().origin.x,
            x_baseline.tick(16).unwrap().origin.x,
        ];

        for vertical_offset in [23.0_f32, 598.0] {
            let mut harness = NoTrailHarness::new(
                (800.0, 800.0),
                23.0,
                1.0,
                logical_position(0, 2),
                rectangle(16.0, 0.0, 2.0, 23.0),
            );
            harness
                .move_to(logical_position(0, 8), rectangle(64.0, 0.0, 2.0, 23.0), 0)
                .expect("should animate");
            let retargeted = harness
                .move_to(
                    logical_position(26, 8),
                    rectangle(64.0, vertical_offset, 2.0, 23.0),
                    16,
                )
                .expect("should animate");
            assert_eq!(
                retargeted.origin.x, baseline_x_positions[0],
                "vertical_offset={vertical_offset}"
            );
            assert_eq!(
                harness.tick(16).unwrap().origin.x,
                baseline_x_positions[1],
                "vertical_offset={vertical_offset}"
            );
        }
    }

    #[test]
    fn no_trail_viewport_constraints_preserve_visibility_and_partial_targets() {
        // Off-screen block cursor jumping into viewport is clamped fully inside, not to a 1px sliver.
        let mut offscreen_block = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds_with_width(-100.0, 0.0, 8.0),
        );
        let frame = offscreen_block
            .move_to(
                logical_position(0, 20),
                bounds_with_width(160.0, 0.0, 8.0),
                0,
            )
            .expect("should animate");
        assert_eq!(frame.origin.x, px(0.0));
        offscreen_block.assert_not_covered(frame, "offscreen block frame 0");
        offscreen_block.assert_animates_uncovered(16, "offscreen block");

        // Scroll-only translation during active animation stays visible and settles when clamped.
        let mut harness = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds(0.0, 0.0),
        );
        harness.set_scroll(0.0, 40.0);
        harness
            .move_to(logical_position(29, 0), bounds(0.0, 540.0), 0)
            .expect("should animate");
        for _ in 0..3 {
            harness.tick(16);
        }
        harness.set_scroll(0.0, 520.0);
        let frame = harness
            .move_to(logical_position(29, 0), bounds(0.0, 60.0), 16)
            .expect("should remain active");
        harness.assert_not_covered(frame, "scroll-only ScrollCursorTop");
        harness.set_scroll(0.0, 580.0);
        assert!(
            harness
                .move_to(logical_position(29, 0), bounds(0.0, 0.0), 16)
                .is_none()
        );

        // Post-advance velocity throw is also clamped into viewport.
        let mut harness = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 14),
            bounds_with_width(119.0, 0.0, 8.5),
        );
        harness.move_to(logical_position(0, 7), bounds_with_width(59.5, 0.0, 8.5), 0);
        harness.move_to(logical_position(0, 0), bounds_with_width(0.0, 0.0, 8.5), 16);
        harness.move_to(
            logical_position(0, 8),
            bounds_with_width(70.98, 0.0, 8.5),
            2,
        );
        harness.set_scroll(70.0, 0.0);
        let frame = harness
            .move_to(
                logical_position(0, 8),
                bounds_with_width(0.98, 0.0, 8.5),
                16,
            )
            .expect("should remain active");
        harness.assert_not_covered(frame, "post-advance velocity throw");

        // Partially visible target: equal-width cursor is not shifted; growing cursor advances
        // size monotonically without snapping or oscillating center backwards.
        let mut equal_width = NoTrailHarness::new(
            (800.0, 600.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds_with_width(-4.0, 0.0, 8.0),
        );
        assert_eq!(
            equal_width
                .move_to(
                    logical_position(1, 0),
                    bounds_with_width(-4.0, 20.0, 8.0),
                    0
                )
                .expect("should animate")
                .origin
                .x,
            px(-4.0)
        );

        // Non-retargeted center_x with growing width at left viewport edge, and fractional-scale
        // growing cursors moving toward partially visible targets: neither center nor visible
        // right edge bounces backwards across frames.
        for (scale, start, target, label) in [
            (
                1.0_f32,
                rectangle(-12.0, 0.0, 8.0, 20.0),
                rectangle(-12.0, 20.0, 16.0, 20.0),
                "narrower-to-wider partially visible",
            ),
            (
                1.0,
                rectangle(-8.0, 0.0, 8.0, 23.0),
                rectangle(-16.0, 200.0, 24.0, 23.0),
                "unchanged center_x growing at viewport edge",
            ),
            (
                1.2,
                rectangle(-72.77, 0.0, 2.0, 23.0),
                rectangle(-7.604, 0.0, 8.0, 23.0),
                "fractional 1.2x growing peeking 1dp",
            ),
            (
                1.2,
                rectangle(-72.77, 0.0, 2.0, 23.0),
                rectangle(-12.0, 200.0, 16.0, 23.0),
                "fractional 1.2x growing multi-frame",
            ),
        ] {
            let mut growing = NoTrailHarness::new(
                (800.0, 600.0),
                f32::from(start.size.height),
                scale,
                logical_position(0, 0),
                start,
            );
            let start_center = start.center().x;
            let target_center = target.center().x;
            let first = growing.move_to(logical_position(1, 0), target, 0);
            let mut previous_center = first.map_or(target_center, |frame| frame.center().x);
            let mut previous_right = first.map_or(target.right(), |frame| frame.right());
            if let Some(frame) = first {
                growing.assert_not_covered(frame, &format!("{label} frame 0"));
                assert!(
                    previous_center >= start_center.min(target_center) - px(GEOMETRY_EPSILON)
                        && previous_center
                            <= start_center.max(target_center) + px(GEOMETRY_EPSILON),
                    "{label} frame 0 center {previous_center:?} overshot [{start_center:?}, {target_center:?}]"
                );
            }
            for step in 1..=30 {
                if let Some(frame) = growing.tick(16) {
                    growing.assert_not_covered(frame, &format!("{label} step {step}"));
                    let current_center = frame.center().x;
                    assert!(
                        current_center >= previous_center - px(GEOMETRY_EPSILON)
                            && current_center <= target_center + px(GEOMETRY_EPSILON),
                        "{label} step {step} center bounced: prev={previous_center:?}, cur={current_center:?}, target={target_center:?}"
                    );
                    assert!(
                        frame.right() >= previous_right - px(GEOMETRY_EPSILON),
                        "{label} step {step} visible right edge jumped backwards: prev={previous_right:?}, cur={:?}",
                        frame.right()
                    );
                    previous_center = current_center;
                    previous_right = frame.right();
                } else {
                    break;
                }
            }
            assert!(!growing.state.active, "{label}: did not settle");
        }

        // Direct check that AxisSpring::set_current assigns a positive animation_length on a
        // non-retargeted axis so it eases smoothly rather than snapping on the next update.
        let mut spring = AxisSpring::default();
        spring.snap(-4.0);
        spring.set_current(-3.0);
        assert!(spring.update(0.016));
        assert!(spring.current > -4.0 && spring.current < -3.0);

        // Wider-to-narrower cursors near either viewport edge stay visible without jumping
        // backwards away from or past the destination center.
        for (start, target) in [
            (
                bounds_with_width(-2.0, 0.0, 16.0),
                bounds_with_width(0.0, 20.0, 8.0),
            ),
            (
                bounds_with_width(786.0, 0.0, 16.0),
                bounds_with_width(792.0, 20.0, 8.0),
            ),
            (
                bounds_with_width(-10.0, 0.0, 16.0),
                bounds_with_width(-4.0, 20.0, 8.0),
            ),
            (
                bounds_with_width(794.0, 0.0, 16.0),
                bounds_with_width(796.0, 20.0, 8.0),
            ),
            (
                bounds_with_width(-10.0, 0.0, 16.0),
                bounds_with_width(-6.0, 20.0, 8.0),
            ),
            (
                bounds_with_width(-100.0, 0.0, 16.0),
                bounds_with_width(0.0, 20.0, 8.0),
            ),
        ] {
            let mut narrowing =
                NoTrailHarness::new((800.0, 600.0), 20.0, 1.0, logical_position(0, 0), start);
            let start_center = start.center().x;
            let target_center = target.center().x;
            let moving_right = target_center >= start_center;
            let (min_center, max_center) = if moving_right {
                (start_center, target_center)
            } else {
                (target_center, start_center)
            };
            let first = narrowing
                .move_to(logical_position(1, 0), target, 0)
                .expect("should animate");
            let mut previous_center = first.center().x;
            assert!(
                previous_center >= min_center - px(GEOMETRY_EPSILON)
                    && previous_center <= max_center + px(GEOMETRY_EPSILON),
                "frame 0 moved outside [{min_center:?}, {max_center:?}]: got {previous_center:?} ({start:?} -> {target:?})"
            );
            narrowing.assert_not_covered(first, "narrowing near edge frame 0");
            let mut saw_tick = false;
            for step in 1..15 {
                if let Some(frame) = narrowing.tick(16) {
                    saw_tick = true;
                    let current_center = frame.center().x;
                    let monotonic = if moving_right {
                        current_center >= previous_center - px(GEOMETRY_EPSILON)
                    } else {
                        current_center <= previous_center + px(GEOMETRY_EPSILON)
                    };
                    assert!(
                        monotonic
                            && current_center >= min_center - px(GEOMETRY_EPSILON)
                            && current_center <= max_center + px(GEOMETRY_EPSILON),
                        "step {step} moved backwards ({start:?} -> {target:?}): prev={previous_center:?}, cur={current_center:?}"
                    );
                    narrowing.assert_not_covered(frame, &format!("narrowing step {step}"));
                    previous_center = current_center;
                }
            }
            assert!(saw_tick, "expected post-move animation ticks");
        }

        // Relaxing dynamic edge insets (minimap/scrollbars) does not snap an active animation.
        for (start, target, inset_bounds, full_bounds) in [
            (
                rectangle(1604.0, 0.0, 2.0, 20.0),
                rectangle(500.0, 0.0, 2.0, 20.0),
                rectangle(0.0, 0.0, 510.0, 600.0),
                rectangle(0.0, 0.0, 600.0, 600.0),
            ),
            (
                rectangle(0.0, 156.0, 2.0, 6.0),
                rectangle(0.0, 138.0, 2.0, 6.0),
                rectangle(0.0, 0.0, 600.0, 147.0),
                rectangle(0.0, 0.0, 600.0, 162.0),
            ),
        ] {
            let mut harness = NoTrailHarness::new(
                (
                    f32::from(full_bounds.size.width),
                    f32::from(full_bounds.size.height),
                ),
                f32::from(start.size.height),
                1.0,
                logical_position(0, 100),
                start,
            );
            harness.viewport.visible_bounds = inset_bounds;
            let first_frame = harness
                .move_to(logical_position(0, 10), target, 0)
                .expect("should animate");
            harness.assert_not_covered(first_frame, "inset frame 0");
            harness.viewport.visible_bounds = full_bounds;
            let next_frame = harness.tick(16).expect("removing inset should not snap");
            harness.assert_not_covered(next_frame, "after inset removed");
        }
    }

    #[test]
    fn no_trail_occluders_merge_handle_clipped_edges_and_diagonal_escapes() {
        // Stacked adjacent occluders (even in unsorted input order) merge into one covering band
        // both vertically and horizontally.
        let mut stacked = NoTrailHarness::new(
            (800.0, 400.0),
            20.0,
            1.0,
            logical_position(0, 0),
            bounds(10.0, 0.0),
        );
        stacked.occluders = vec![
            rectangle(0.0, 60.0, 800.0, 40.0),
            rectangle(0.0, 20.0, 800.0, 40.0),
        ];
        stacked
            .move_to(logical_position(6, 0), bounds(10.0, 120.0), 0)
            .expect("should animate");
        stacked.assert_animates_uncovered(16, "stacked");

        let mut horizontal_stacked = NoTrailHarness::new(
            (800.0, 400.0),
            20.0,
            1.0,
            logical_position(0, 0),
            rectangle(100.0, 50.0, 8.0, 20.0),
        );
        horizontal_stacked.occluders = vec![
            rectangle(160.0, 0.0, 40.0, 300.0),
            rectangle(120.0, 0.0, 40.0, 300.0),
        ];
        horizontal_stacked
            .move_to(
                logical_position(0, 15),
                rectangle(220.0, 50.0, 8.0, 20.0),
                0,
            )
            .expect("should animate");
        horizontal_stacked.assert_animates_uncovered(16, "horizontal stacked");

        // Occluders snap edges identically to GPUI `paint_quad` (1.25x: y=10.7, h=10.7 snaps to
        // device rows 13..27, not 13..26).
        let mut edge_snapped = NoTrailHarness::new(
            (400.0, 200.0),
            20.0,
            1.25,
            logical_position(0, 0),
            rectangle(50.0, 20.8, 8.0, 0.8),
        );
        edge_snapped.occluders = vec![rectangle(0.0, 10.7, 400.0, 10.7)];
        let frame = edge_snapped
            .move_to(logical_position(2, 0), rectangle(50.0, 60.0, 8.0, 0.8), 0)
            .expect("should animate");
        edge_snapped.assert_not_covered(frame, "1.25x edge-snapped occluder frame 0");
        assert!(
            frame.origin.y >= px(21.6) - px(GEOMETRY_EPSILON),
            "cursor on device row 26 should exit past row 27 (21.6px), got {:?}",
            frame.origin.y
        );

        // Clipped right/bottom viewport edge combined with an occluder at 1.2x stays visible
        // through full settlement (including fractional width rounding in bottom_clipped).
        let mut right_clipped = NoTrailHarness::new(
            (400.0, 300.0),
            23.0,
            1.2,
            logical_position(0, 0),
            rectangle(396.0, 67.0, 16.0, 23.0),
        );
        right_clipped.viewport.visible_bounds = rectangle(40.0, 42.0, 360.0, 258.0);
        right_clipped.occluders = vec![rectangle(0.0, 100.0, 400.0, 80.0)];
        right_clipped
            .move_to(
                logical_position(8, 0),
                rectangle(387.0, 200.0, 16.0, 23.0),
                0,
            )
            .expect("should animate");
        right_clipped.assert_animates_uncovered(16, "right clipped");

        let mut bottom_clipped = NoTrailHarness::new(
            (400.0, 300.0),
            23.0,
            1.2,
            logical_position(14, 0),
            rectangle(237.0, 334.0, 16.0, 23.0),
        );
        bottom_clipped.occluders = vec![rectangle(4.0, 266.0, 392.0, 35.0)];
        let first_frame = bottom_clipped
            .move_to(
                logical_position(12, 0),
                rectangle(388.0, 284.0, 8.0, 23.0),
                0,
            )
            .expect("should animate");
        bottom_clipped.assert_not_covered(first_frame, "bottom clipped frame 0");
        bottom_clipped.assert_animates_uncovered(16, "bottom clipped");

        // Animating cursor size (growing or shrinking) against occluders and viewport edges
        // advances size monotonically rather than leaving the cursor 0% exposed or >50% covered.
        for (scale, viewport_size, visible_bounds, occluders, start, target, label) in [
            (
                1.0_f32,
                (400.0, 300.0),
                rectangle(0.0, 0.0, 400.0, 300.0),
                vec![rectangle(202.0, 0.0, 198.0, 300.0)],
                rectangle(210.0, 50.0, 2.0, 23.0),
                rectangle(200.0, 50.0, 16.0, 23.0),
                "growing bar to block at occluder edge",
            ),
            (
                1.0,
                (200.0, 300.0),
                rectangle(0.0, 0.0, 200.0, 300.0),
                vec![rectangle(100.0, 0.0, 92.0, 300.0)],
                rectangle(160.0, 50.0, 32.0, 23.0),
                rectangle(192.0, 50.0, 8.0, 23.0),
                "shrinking width at viewport edge + occluder",
            ),
            (
                1.5,
                (400.0, 342.0),
                rectangle(0.0, 42.0, 400.0, 300.0),
                vec![rectangle(0.0, 48.667, 392.0, 44.0)],
                rectangle(118.0, 32.0, 2.0, 22.667),
                rectangle(22.667, 44.0, 8.0, 2.0),
                "1.5x shrinking height at viewport edge + occluder",
            ),
            (
                1.0,
                (400.0, 192.0),
                rectangle(0.0, 42.0, 400.0, 150.0),
                vec![
                    rectangle(0.0, 75.0, 400.0, 20.0),
                    rectangle(0.0, 100.0, 400.0, 44.0),
                ],
                rectangle(-34.85, 95.21, 2.0, 23.0),
                rectangle(370.80, 95.21, 2.0, 2.0),
                "shrinking across two occluders around clean gap",
            ),
        ] {
            let mut harness =
                NoTrailHarness::new(viewport_size, 23.0, scale, logical_position(0, 0), start);
            harness.viewport.visible_bounds = visible_bounds;
            harness.occluders = occluders;
            let first = harness
                .move_to(logical_position(1, 1), target, 0)
                .expect("should animate");
            harness.assert_not_covered(first, &format!("{label} frame 0"));
            harness.assert_animates_uncovered(16, label);
        }

        // Diagonal move across a partial-width occluder exits horizontally without snapping Y,
        // including when the target's bottom edge extends past the occluder's bottom edge.
        for (target_y, max_intermediate_y) in [(150.0_f32, 149.0_f32), (185.0, 180.0)] {
            let mut diagonal = NoTrailHarness::new(
                (400.0, 300.0),
                23.0,
                1.0,
                logical_position(6, 6),
                rectangle(50.0, 140.0, 8.0, 23.0),
            );
            diagonal.occluders = vec![rectangle(100.0, 100.0, 100.0, 100.0)];
            diagonal
                .move_to(
                    logical_position(6, 30),
                    rectangle(250.0, target_y, 8.0, 23.0),
                    0,
                )
                .expect("should animate");
            let next_frame = diagonal.tick(33).expect("should animate");
            diagonal.assert_not_covered(next_frame, "diagonal partial occluder");
            assert!(
                next_frame.origin.y < px(max_intermediate_y),
                "vertical axis should not snap to target y={target_y}, got {:?}",
                next_frame.origin.y
            );
        }

        // Diagonal move when both axes fully clear chooses the shorter exit (horizontal past a
        // tall narrow occluder) and avoids stepping into an adjacent L-shaped occluder.
        let mut narrow_vertical = NoTrailHarness::new(
            (400.0, 350.0),
            23.0,
            1.0,
            logical_position(1, 1),
            rectangle(102.0, 20.0, 8.0, 23.0),
        );
        narrow_vertical.occluders = vec![rectangle(100.0, 0.0, 14.0, 250.0)];
        let frame = narrow_vertical
            .move_to(
                logical_position(12, 20),
                rectangle(220.0, 280.0, 8.0, 23.0),
                0,
            )
            .expect("should animate");
        narrow_vertical.assert_not_covered(frame, "tall narrow vertical occluder");
        assert_eq!(frame.origin, point(px(114.0), px(20.0)));

        let mut l_shaped = NoTrailHarness::new(
            (400.0, 350.0),
            23.0,
            1.0,
            logical_position(5, 5),
            rectangle(120.0, 110.0, 8.0, 23.0),
        );
        l_shaped.occluders = vec![
            rectangle(100.0, 100.0, 100.0, 50.0),
            rectangle(100.0, 150.0, 100.0, 100.0),
        ];
        let frame = l_shaped
            .move_to(
                logical_position(12, 25),
                rectangle(250.0, 270.0, 8.0, 23.0),
                0,
            )
            .expect("should animate");
        l_shaped.assert_not_covered(frame, "L-shaped occluders");
        assert_eq!(frame.origin, point(px(200.0), px(110.0)));

        // Diagonal move across a 1-row inline Near block escapes horizontally instead of staying
        // >50% hidden while Y approaches the block's top edge asymptotically.
        let mut inline_near = NoTrailHarness::new(
            (800.0, 600.0),
            23.0,
            1.0,
            logical_position(0, 45),
            rectangle(380.0, 0.0, 2.0, 23.0),
        );
        inline_near.occluders = vec![rectangle(100.0, 23.0, 300.0, 23.0)];
        inline_near
            .move_to(logical_position(1, 10), rectangle(80.0, 23.0, 2.0, 23.0), 0)
            .expect("should animate");
        inline_near.assert_animates_uncovered(16, "inline near");

        // A block cursor protruding 1px past an occluder's right edge still exits vertically.
        let mut partial_cross = NoTrailHarness::new(
            (985.0, 600.0),
            23.0,
            1.0,
            logical_position(0, 120),
            rectangle(974.0, 46.0, 8.0, 23.0),
        );
        partial_cross.occluders = (0..8)
            .map(|index| rectangle(4.0, (index * 3) as f32 * 23.0 + 4.0, 977.0, 38.0))
            .collect();
        for step in 1..8 {
            let frame = partial_cross
                .move_to(
                    logical_position(step * 3 + 2, 120),
                    rectangle(974.0, (step * 3 + 2) as f32 * 23.0, 8.0, 23.0),
                    33,
                )
                .expect("should animate");
            partial_cross.assert_not_covered(frame, &format!("partial cross step {step}"));
        }

        // Split coverage across two disjoint occluders separated by a small gap (4px header +
        // custom block gap, or 8px gap between adjacent folded headers) exits past the gap.
        let mut header_and_block = NoTrailHarness::new(
            (800.0, 600.0),
            23.0,
            1.0,
            logical_position(1, 0),
            rectangle(50.0, 23.0, 2.0, 23.0),
        );
        header_and_block.occluders = vec![
            rectangle(4.0, 50.0, 792.0, 38.0),
            rectangle(0.0, 92.0, 800.0, 115.0),
        ];
        header_and_block
            .move_to(
                logical_position(11, 0),
                rectangle(50.0, 253.0, 2.0, 23.0),
                0,
            )
            .expect("should animate");
        header_and_block.assert_animates_uncovered(30, "header + block gap");

        for scale in [1.0_f32, 1.25, 1.75, 2.0] {
            let mut folded_gap = NoTrailHarness::new(
                (1000.0, 120.0 * 23.0),
                23.0,
                scale,
                logical_position(2, 0),
                rectangle(50.0, 46.0, 2.0, 23.0),
            );
            let mut text_rows = Vec::new();
            let mut row = 0_u32;
            for _ in 0..10 {
                folded_gap
                    .occluders
                    .push(rectangle(4.0, row as f32 * 23.0 + 4.0, 992.0, 38.0));
                text_rows.push(row + 2);
                for folded in 0..3 {
                    let folded_row = row + 3 + folded * 2;
                    folded_gap.occluders.push(rectangle(
                        4.0,
                        folded_row as f32 * 23.0 + 4.0,
                        992.0,
                        38.0,
                    ));
                }
                row += 9;
            }
            for (step, &target_row) in text_rows.iter().enumerate().skip(1) {
                let frame = folded_gap
                    .move_to(
                        logical_position(target_row, 0),
                        rectangle(50.0, target_row as f32 * 23.0, 2.0, 23.0),
                        33,
                    )
                    .expect("should animate");
                folded_gap
                    .assert_not_covered(frame, &format!("folded gap scale={scale} step={step}"));
            }
        }

        // Exiting a covering band moves the full cursor past the band in all 4 directions
        // when more than half of the moving cursor is covered, without moving at <= 50% coverage.
        for (start, target, occluder, expected_origin) in [
            (
                rectangle(50.0, 110.0, 2.0, 23.0),
                rectangle(50.0, 220.0, 2.0, 23.0),
                rectangle(0.0, 100.0, 400.0, 50.0),
                point(px(50.0), px(150.0)),
            ),
            (
                rectangle(50.0, 89.0, 2.0, 23.0),
                rectangle(50.0, 220.0, 2.0, 23.0),
                rectangle(0.0, 100.0, 400.0, 50.0),
                point(px(50.0), px(150.0)),
            ),
            (
                rectangle(50.0, 88.0, 2.0, 23.0),
                rectangle(50.0, 220.0, 2.0, 23.0),
                rectangle(0.0, 100.0, 400.0, 50.0),
                point(px(50.0), px(88.0)),
            ),
            (
                rectangle(50.0, 110.0, 2.0, 23.0),
                rectangle(50.0, 20.0, 2.0, 23.0),
                rectangle(0.0, 100.0, 400.0, 50.0),
                point(px(50.0), px(77.0)),
            ),
            (
                rectangle(50.0, 138.0, 2.0, 23.0),
                rectangle(50.0, 20.0, 2.0, 23.0),
                rectangle(0.0, 100.0, 400.0, 50.0),
                point(px(50.0), px(77.0)),
            ),
            (
                rectangle(110.0, 50.0, 8.0, 23.0),
                rectangle(240.0, 50.0, 8.0, 23.0),
                rectangle(100.0, 0.0, 50.0, 300.0),
                point(px(150.0), px(50.0)),
            ),
            (
                rectangle(97.0, 50.0, 8.0, 23.0),
                rectangle(240.0, 50.0, 8.0, 23.0),
                rectangle(100.0, 0.0, 50.0, 300.0),
                point(px(150.0), px(50.0)),
            ),
            (
                rectangle(96.0, 50.0, 8.0, 23.0),
                rectangle(240.0, 50.0, 8.0, 23.0),
                rectangle(100.0, 0.0, 50.0, 300.0),
                point(px(96.0), px(50.0)),
            ),
            (
                rectangle(110.0, 50.0, 8.0, 23.0),
                rectangle(20.0, 50.0, 8.0, 23.0),
                rectangle(100.0, 0.0, 50.0, 300.0),
                point(px(92.0), px(50.0)),
            ),
            (
                rectangle(145.0, 50.0, 8.0, 23.0),
                rectangle(20.0, 50.0, 8.0, 23.0),
                rectangle(100.0, 0.0, 50.0, 300.0),
                point(px(92.0), px(50.0)),
            ),
        ] {
            let mut full_exit =
                NoTrailHarness::new((400.0, 300.0), 23.0, 1.0, logical_position(0, 0), start);
            full_exit.occluders = vec![occluder];
            let frame = full_exit
                .move_to(logical_position(1, 1), target, 0)
                .expect("should animate");
            assert_eq!(frame.origin, expected_origin);
        }
    }

    #[test]
    fn toggling_trail_switches_animation_mode() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        let test_viewport = viewport(0.0);
        let no_occluders = Occluders::default();

        state.update(
            logical_position(0, 0),
            bounds(0.0, 0.0),
            test_viewport,
            &no_occluders,
            false,
            now,
        );
        assert!(matches!(
            state.update(
                logical_position(0, 10),
                bounds(100.0, 0.0),
                test_viewport,
                &no_occluders,
                false,
                now
            ),
            Some(AnimatedCursor::Rectangle(_))
        ));
        // Mid-animation toggles snap cleanly in both directions; idle toggles convert mode.
        assert!(
            state
                .update(
                    logical_position(0, 10),
                    bounds(100.0, 0.0),
                    test_viewport,
                    &no_occluders,
                    true,
                    now + Duration::from_millis(16),
                )
                .is_none()
        );
        assert!(matches!(
            state.update(
                logical_position(0, 20),
                bounds(200.0, 0.0),
                test_viewport,
                &no_occluders,
                true,
                now + Duration::from_millis(32),
            ),
            Some(AnimatedCursor::Trail(_))
        ));
        assert!(
            state
                .update(
                    logical_position(0, 20),
                    bounds(200.0, 0.0),
                    test_viewport,
                    &no_occluders,
                    false,
                    now + Duration::from_millis(48),
                )
                .is_none()
        );
        let Some(AnimatedCursor::Trail(corners)) = state.update(
            logical_position(0, 30),
            bounds(300.0, 0.0),
            test_viewport,
            &no_occluders,
            true,
            now + Duration::from_millis(64),
        ) else {
            panic!("expected trail animation after idle false->true toggle");
        };
        assert_eq!(corners[0].x, px(200.0));

        // Let the trail animation settle, then verify idle true->false toggle animates from the
        // settled rectangle rather than snapping.
        for step in 1..=30 {
            if state
                .update(
                    logical_position(0, 30),
                    bounds(300.0, 0.0),
                    test_viewport,
                    &no_occluders,
                    true,
                    now + Duration::from_millis(64 + step * 16),
                )
                .is_none()
            {
                break;
            }
        }
        assert!(!state.active);
        let Some(AnimatedCursor::Rectangle(frame)) = state.update(
            logical_position(0, 40),
            bounds(400.0, 0.0),
            test_viewport,
            &no_occluders,
            false,
            now + Duration::from_millis(600),
        ) else {
            panic!("expected rectangle animation after idle true->false toggle");
        };
        assert_eq!(frame.origin.x, px(300.0));
    }
}
