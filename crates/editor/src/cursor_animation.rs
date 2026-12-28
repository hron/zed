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
pub(crate) struct DeviceRect {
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

    pub(crate) fn from_edges(bounds: Bounds<Pixels>, scale_factor: f32) -> Self {
        Self {
            left: snap_device_pixel(bounds.left().into(), scale_factor),
            top: snap_device_pixel(bounds.top().into(), scale_factor),
            right: snap_device_pixel(bounds.right().into(), scale_factor),
            bottom: snap_device_pixel(bounds.bottom().into(), scale_factor),
        }
    }

    pub(crate) fn from_cover(bounds: Bounds<Pixels>, scale_factor: f32) -> Self {
        if bounds.is_empty()
            || !scale_factor.is_finite()
            || scale_factor <= 0.0
            || !f32::from(bounds.origin.x).is_finite()
            || !f32::from(bounds.origin.y).is_finite()
            || !f32::from(bounds.size.width).is_finite()
            || !f32::from(bounds.size.height).is_finite()
        {
            return Self::default();
        }
        let left = (f32::from(bounds.left()) * scale_factor).floor();
        let top = (f32::from(bounds.top()) * scale_factor).floor();
        let right = (f32::from(bounds.right()) * scale_factor).ceil().max(left);
        let bottom = (f32::from(bounds.bottom()) * scale_factor).ceil().max(top);
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::default();
        }
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        !(self.left < self.right && self.top < self.bottom)
    }

    fn is_finite(self) -> bool {
        self.left.is_finite()
            && self.top.is_finite()
            && self.right.is_finite()
            && self.bottom.is_finite()
    }

    fn area(self) -> f32 {
        (self.right - self.left).max(0.0) * (self.bottom - self.top).max(0.0)
    }

    fn span(self, vertical: bool) -> (f32, f32) {
        if vertical {
            (self.top, self.bottom)
        } else {
            (self.left, self.right)
        }
    }

    /// Returns a logical mask whose intersection with `parent_mask` covers the exact same device
    /// pixels as `self.intersect(Self::from_cover(parent_mask, scale_factor))`.
    pub(crate) fn content_mask_within(
        self,
        parent_mask: Bounds<Pixels>,
        scale_factor: f32,
    ) -> DeviceContentMask {
        if !self.is_finite() || self.is_empty() || !scale_factor.is_finite() || scale_factor <= 0.0
        {
            return DeviceContentMask::Empty;
        }
        let parent_device = Self::from_cover(parent_mask, scale_factor);
        if !parent_device.is_finite() || parent_device.is_empty() {
            return DeviceContentMask::Empty;
        }
        let visible = self.intersect(parent_device);
        if !visible.is_finite() || visible.is_empty() {
            return DeviceContentMask::Empty;
        }
        if visible == parent_device {
            return DeviceContentMask::Parent;
        }
        let Some((origin_x, width)) = mask_span_within(
            visible.left,
            visible.right,
            f32::from(parent_mask.origin.x),
            f32::from(parent_mask.size.width),
            parent_device.left,
            parent_device.right,
            scale_factor,
        ) else {
            return DeviceContentMask::Empty;
        };
        let Some((origin_y, height)) = mask_span_within(
            visible.top,
            visible.bottom,
            f32::from(parent_mask.origin.y),
            f32::from(parent_mask.size.height),
            parent_device.top,
            parent_device.bottom,
            scale_factor,
        ) else {
            return DeviceContentMask::Empty;
        };
        DeviceContentMask::Clip(Bounds::new(
            point(px(origin_x), px(origin_y)),
            size(px(width), px(height)),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DeviceContentMask {
    Empty,
    Parent,
    Clip(Bounds<Pixels>),
}

fn logical_at_or_above_device_pixel(device_pixel: f32, scale_factor: f32) -> f32 {
    if device_pixel == 0.0 {
        return 0.0;
    }
    let mut logical = device_pixel / scale_factor;
    for _ in 0..8 {
        if !logical.is_finite() || (logical * scale_factor).floor() >= device_pixel {
            break;
        }
        logical = logical.next_up();
    }
    for _ in 0..8 {
        if !logical.is_finite() {
            break;
        }
        let previous = logical.next_down();
        if !previous.is_finite() || (previous * scale_factor).floor() < device_pixel {
            break;
        }
        logical = previous;
    }
    logical
}

fn logical_at_or_below_device_pixel(device_pixel: f32, scale_factor: f32) -> f32 {
    if device_pixel == 0.0 {
        return 0.0;
    }
    let mut logical = device_pixel / scale_factor;
    for _ in 0..8 {
        if !logical.is_finite() || (logical * scale_factor).ceil() <= device_pixel {
            break;
        }
        logical = logical.next_down();
    }
    for _ in 0..8 {
        if !logical.is_finite() {
            break;
        }
        let next = logical.next_up();
        if !next.is_finite() || (next * scale_factor).ceil() > device_pixel {
            break;
        }
        logical = next;
    }
    logical
}

fn mask_span_within(
    visible_start: f32,
    visible_end: f32,
    parent_origin: f32,
    parent_size: f32,
    parent_device_start: f32,
    parent_device_end: f32,
    scale_factor: f32,
) -> Option<(f32, f32)> {
    let parent_end = parent_origin + parent_size;
    let mut start = if visible_start == parent_device_start {
        parent_origin
    } else {
        logical_at_or_above_device_pixel(visible_start, scale_factor)
    };
    let end = if visible_end == parent_device_end {
        parent_end
    } else {
        logical_at_or_below_device_pixel(visible_end, scale_factor)
    };
    if !start.is_finite() || !end.is_finite() || end <= start {
        return None;
    }

    let mut span_size = if start == parent_origin && end == parent_end {
        parent_size
    } else {
        end - start
    };
    for _ in 0..8 {
        if span_size <= 0.0 {
            return None;
        }
        // Mirror GPUI's `Bounds::intersect` + `Window::cover_bounds` so rounding in
        // `origin + (end - origin)` neither expands nor shrinks the resulting device-pixel mask.
        let intersected_start = start.max(parent_origin);
        let intersected_end = (start + span_size).min(parent_end).max(intersected_start);
        let intersected_size = intersected_end - intersected_start;
        if intersected_size <= 0.0 {
            return None;
        }
        let rounded_end = intersected_start + intersected_size;
        let covered_start = (intersected_start * scale_factor).floor();
        let covered_end = (rounded_end * scale_factor).ceil().max(covered_start);
        if covered_start == visible_start && covered_end == visible_end {
            return Some((start, span_size));
        }
        if covered_end > visible_end {
            let reduced_end = rounded_end.next_down();
            let next_size = reduced_end - start;
            span_size = if next_size < span_size {
                next_size
            } else {
                span_size.next_down()
            };
        } else if covered_start == visible_start && covered_end < visible_end {
            if start + span_size < end {
                span_size = span_size.next_up();
            } else {
                let deficit = end - rounded_end;
                let jumped = if deficit > 0.0 {
                    start + deficit
                } else {
                    start
                };
                let mut next_start = if jumped > start {
                    jumped
                } else {
                    start.next_up()
                };
                if !next_start.is_finite()
                    || next_start >= end
                    || (next_start * scale_factor).floor() != visible_start
                {
                    let upper_limit =
                        logical_at_or_above_device_pixel(visible_start + 1.0, scale_factor)
                            .min(end);
                    next_start = start + (upper_limit - start) * 0.5;
                }
                if !next_start.is_finite()
                    || next_start <= start
                    || next_start >= end
                    || (next_start * scale_factor).floor() != visible_start
                {
                    return None;
                }
                start = next_start;
                span_size = end - start;
            }
        } else {
            return None;
        }
    }
    None
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Occluders {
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
        Self { rects }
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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct AxisSpring {
    current: f64,
    target: f64,
    velocity: f64,
    animation_length: f32,
}

impl AxisSpring {
    fn snap(&mut self, value: f64) {
        self.current = value;
        self.target = value;
        self.velocity = 0.0;
        self.animation_length = 0.0;
    }

    fn translate(&mut self, delta: f64) {
        self.current += delta;
        self.target += delta;
    }

    fn set_current(&mut self, value: f64) {
        self.current = value;
        self.velocity = 0.0;
    }

    fn sync_target(&mut self, target: f64) {
        if self.target == target {
            return;
        }
        if self.current == self.target && self.velocity == 0.0 {
            self.current = target;
            self.target = target;
        } else {
            self.target = target;
        }
    }

    fn retarget(&mut self, target: f64, animation_length: f32, reset_velocity: bool) {
        self.animation_length = animation_length;
        if reset_velocity {
            self.velocity = 0.0;
        }
        self.target = target;
    }

    fn update(&mut self, elapsed_seconds: f32) -> bool {
        if !elapsed_seconds.is_finite()
            || elapsed_seconds < 0.0
            || !self.animation_length.is_finite()
            || self.animation_length <= elapsed_seconds
        {
            self.current = self.target;
            self.velocity = 0.0;
            return false;
        }

        // A zero-length tick (e.g. a re-render within the same frame) must not mutate state;
        // otherwise snapping a sub-epsilon residual here would make the painted rectangle depend
        // on how many times a frame was laid out.
        if elapsed_seconds == 0.0 {
            return self.is_active();
        }

        let position = self.target - self.current;
        if position.abs() < SPRING_RESET_EPSILON as f64 {
            self.current = self.target;
            self.velocity = 0.0;
            return false;
        }

        let elapsed = elapsed_seconds as f64;
        let angular_frequency = 4.0 / self.animation_length as f64;
        let combined_velocity = position * angular_frequency + self.velocity;
        let decay = (-angular_frequency * elapsed).exp();
        let next_position = (position + combined_velocity * elapsed) * decay;
        let next_velocity = decay
            * (-position * angular_frequency - combined_velocity * elapsed * angular_frequency
                + combined_velocity);

        if !next_position.is_finite()
            || !next_velocity.is_finite()
            || next_position.abs() < SPRING_RESET_EPSILON as f64
        {
            self.current = self.target;
            self.velocity = 0.0;
            return false;
        }

        self.current = self.target - next_position;
        self.velocity = next_velocity;
        self.is_active()
    }

    fn is_active(self) -> bool {
        (self.target - self.current).abs() > CORNER_ACTIVE_DISTANCE as f64
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RectangleAnimation {
    center_x: AxisSpring,
    center_y: AxisSpring,
    width: AxisSpring,
    height: AxisSpring,
}

impl RectangleAnimation {
    fn center_f64(geometry: CursorGeometry) -> (f64, f64) {
        (
            geometry.origin.x as f64 + geometry.width as f64 * 0.5,
            geometry.origin.y as f64 + geometry.height as f64 * 0.5,
        )
    }

    fn geometry_from_f64(center_x: f64, center_y: f64, width: f64, height: f64) -> CursorGeometry {
        CursorGeometry {
            origin: AnimationPoint {
                x: (center_x - width * 0.5) as f32,
                y: (center_y - height * 0.5) as f32,
            },
            width: width as f32,
            height: height as f32,
        }
    }

    fn current_geometry(self) -> CursorGeometry {
        Self::geometry_from_f64(
            self.center_x.current,
            self.center_y.current,
            self.width.current,
            self.height.current,
        )
    }

    fn target_geometry(self) -> CursorGeometry {
        Self::geometry_from_f64(
            self.center_x.target,
            self.center_y.target,
            self.width.target,
            self.height.target,
        )
    }

    fn current_bounds(self) -> Bounds<Pixels> {
        let geometry = self.current_geometry();
        Bounds {
            origin: point(px(geometry.origin.x), px(geometry.origin.y)),
            size: size(px(geometry.width), px(geometry.height)),
        }
    }

    fn snap(&mut self, geometry: CursorGeometry) {
        let (center_x, center_y) = Self::center_f64(geometry);
        self.center_x.snap(center_x);
        self.center_y.snap(center_y);
        self.width.snap(geometry.width as f64);
        self.height.snap(geometry.height as f64);
    }

    fn translate(&mut self, delta: AnimationPoint) {
        self.center_x.translate(delta.x as f64);
        self.center_y.translate(delta.y as f64);
    }

    fn retarget(&mut self, geometry: CursorGeometry) {
        let (target_center_x, target_center_y) = Self::center_f64(geometry);
        let x_changed = !nearly_equal(target_center_x as f32, self.center_x.target as f32);
        let y_changed = !nearly_equal(target_center_y as f32, self.center_y.target as f32);
        let width_changed = !nearly_equal(geometry.width, self.width.target as f32);
        let height_changed = !nearly_equal(geometry.height, self.height.target as f32);

        let horizontal_jump = (target_center_x as f32 - self.center_x.target as f32)
            / geometry.width.max(f32::EPSILON);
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
                .retarget(target_center_x, move_duration, reset_position_velocity);
        } else {
            self.center_x.sync_target(target_center_x);
        }
        if y_changed {
            self.center_y
                .retarget(target_center_y, move_duration, reset_position_velocity);
        } else {
            self.center_y.sync_target(target_center_y);
        }
        if width_changed {
            self.width
                .retarget(geometry.width as f64, move_duration, true);
        } else {
            self.width.sync_target(geometry.width as f64);
        }
        if height_changed {
            self.height
                .retarget(geometry.height as f64, move_duration, true);
        } else {
            self.height.sync_target(geometry.height as f64);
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
        if visible_device.is_empty() {
            return;
        }

        let target_device = DeviceRect::from_geometry(self.target_geometry(), scale_factor);
        let (target_visible, target_exposed) =
            occluders.exposed_area(target_device, visible_device);
        if target_visible.is_empty() {
            return;
        }

        if target_exposed <= 0.0 {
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

        self.constrain_to_viewport_preserving_visibility(
            visible_device,
            scale_factor,
            &is_satisfied,
        );
        if !is_satisfied(self.current_geometry()) {
            self.constrain_to_occluders(
                visible_device,
                target_visible,
                occluders,
                scale_factor,
                require_half_of_full,
                &is_satisfied,
            );
            // Re-run guarded viewport clamping after occluder resolution (which may have shrunk
            // size and unlocked a valid viewport clamp) so `constrain` reaches a fixed point in
            // one call and is strictly idempotent.
            self.constrain_to_viewport_preserving_visibility(
                visible_device,
                scale_factor,
                &is_satisfied,
            );
        }
    }

    fn constrain_to_viewport_preserving_visibility(
        &mut self,
        visible_device: DeviceRect,
        scale_factor: f32,
        is_satisfied: &impl Fn(CursorGeometry) -> bool,
    ) {
        for _ in 0..2 {
            let before_pass = *self;
            for vertical in [false, true] {
                let was_satisfied = is_satisfied(self.current_geometry());
                let saved = *self;
                if vertical {
                    constrain_axis_to_viewport(
                        &mut self.center_y,
                        &mut self.height,
                        visible_device.top,
                        visible_device.bottom,
                        scale_factor,
                    );
                } else {
                    constrain_axis_to_viewport(
                        &mut self.center_x,
                        &mut self.width,
                        visible_device.left,
                        visible_device.right,
                        scale_factor,
                    );
                }
                if was_satisfied && !is_satisfied(self.current_geometry()) {
                    *self = saved;
                }
            }
            if *self == before_pass {
                break;
            }
        }
    }

    fn constrain_to_occluders(
        &mut self,
        visible_device: DeviceRect,
        target_visible: DeviceRect,
        occluders: &Occluders,
        scale_factor: f32,
        require_half_of_full: bool,
        is_satisfied: &impl Fn(CursorGeometry) -> bool,
    ) {
        let scale = scale_factor as f64;

        let max_iterations = occluders.rects.len() + 2;
        for _ in 0..=max_iterations {
            let current_geometry = self.current_geometry();
            if is_satisfied(current_geometry) {
                return;
            }
            let current_device = DeviceRect::from_geometry(current_geometry, scale_factor);
            let current_visible = current_device.intersect(visible_device);
            if current_visible.is_empty() {
                break;
            }

            // Evaluate every intersecting occluder along both axes so overlapping or stacked
            // occluders can't hide a cleaner exit. Rank by immediate satisfaction, then full-clear
            // tier, then lower hidden ratio (when not yet satisfied), then shorter center travel.
            let mut best_center_move: Option<(bool, f64)> = None;
            let mut best_score: Option<(bool, bool, f32, f64)> = None;
            for &occluder in &occluders.rects {
                if occluder.intersect(current_visible).is_empty() {
                    continue;
                }
                for vertical in [true, false] {
                    let (axis, current_size, (current_start, current_end)) = if vertical {
                        (
                            self.center_y,
                            self.height.current,
                            current_device.span(true),
                        )
                    } else {
                        (
                            self.center_x,
                            self.width.current,
                            current_device.span(false),
                        )
                    };
                    if axis.target == axis.current {
                        continue;
                    }
                    let current_size_device = (current_end - current_start).max(1.0);
                    let (occluder_start, occluder_end) = occluder.span(vertical);
                    let (visible_start, visible_end) = visible_device.span(vertical);
                    let (target_start, target_end) = target_visible.span(vertical);
                    let moving_forward = axis.target > axis.current;
                    let edge = if moving_forward {
                        if occluder_end >= visible_end || target_end <= occluder_end {
                            continue;
                        }
                        occluder_end
                    } else {
                        if occluder_start <= visible_start || target_start >= occluder_start {
                            continue;
                        }
                        occluder_start
                    };
                    let full_clear = if moving_forward {
                        target_start >= edge
                    } else {
                        target_end <= edge
                    };
                    let new_center = if moving_forward {
                        (edge as f64 / scale + current_size * 0.5).clamp(axis.current, axis.target)
                    } else {
                        ((edge - current_size_device) as f64 / scale + current_size * 0.5)
                            .clamp(axis.target, axis.current)
                    };
                    if new_center == axis.current {
                        continue;
                    }
                    let displacement = (new_center - axis.current).abs();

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
                        Some((best_satisfied, best_clear, best_hidden, best_displacement)) => {
                            if satisfied != best_satisfied {
                                satisfied
                            } else if full_clear != best_clear {
                                full_clear
                            } else if !satisfied && (hidden_ratio - best_hidden).abs() > 1e-4 {
                                hidden_ratio < best_hidden
                            } else {
                                displacement < best_displacement
                            }
                        }
                    };
                    if is_better {
                        best_score = Some((satisfied, full_clear, hidden_ratio, displacement));
                        best_center_move = Some((vertical, new_center));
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
            break;
        }

        if is_satisfied(self.current_geometry()) {
            return;
        }

        let size_candidate = |is_height: bool| {
            let (axis, fixed_size) = if is_height {
                (self.height, self.width.current)
            } else {
                (self.width, self.height.current)
            };
            let make = |value: f64| {
                let (width, height) = if is_height {
                    (fixed_size, value)
                } else {
                    (value, fixed_size)
                };
                Self::geometry_from_f64(self.center_x.current, self.center_y.current, width, height)
            };
            (axis.target != axis.current && is_satisfied(make(axis.target))).then(|| {
                minimal_monotonic_value(axis.current, axis.target, |value| {
                    is_satisfied(make(value))
                })
            })
        };

        match (size_candidate(false), size_candidate(true)) {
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
            (None, None) => {}
        }

        // Before advancing all 4 axes together, check whether advancing a single axis jointly with
        // its own size satisfies visibility (e.g. an oversized cursor shrinking in a narrow pane)
        // so an unoccluded orthogonal axis is never prematurely snapped.
        let axis_pair_candidate = |vertical: bool| {
            let (center, size) = if vertical {
                (self.center_y, self.height)
            } else {
                (self.center_x, self.width)
            };
            if center.target == center.current && size.target == size.current {
                return None;
            }
            let make = |fraction: f64| {
                let next_center = lerp_endpoint(center.current, center.target, fraction);
                let next_size = lerp_endpoint(size.current, size.target, fraction);
                if vertical {
                    Self::geometry_from_f64(
                        self.center_x.current,
                        next_center,
                        self.width.current,
                        next_size,
                    )
                } else {
                    Self::geometry_from_f64(
                        next_center,
                        self.center_y.current,
                        next_size,
                        self.height.current,
                    )
                }
            };
            is_satisfied(make(1.0))
                .then(|| minimal_monotonic_value(0.0, 1.0, |fraction| is_satisfied(make(fraction))))
        };

        let chosen_pair = match (axis_pair_candidate(false), axis_pair_candidate(true)) {
            (Some(horizontal), Some(vertical)) => Some(if horizontal <= vertical {
                (false, horizontal)
            } else {
                (true, vertical)
            }),
            (Some(horizontal), None) => Some((false, horizontal)),
            (None, Some(vertical)) => Some((true, vertical)),
            (None, None) => None,
        };
        if let Some((vertical, fraction)) = chosen_pair {
            let (center, size) = if vertical {
                (&mut self.center_y, &mut self.height)
            } else {
                (&mut self.center_x, &mut self.width)
            };
            for axis in [center, size] {
                let next = lerp_endpoint(axis.current, axis.target, fraction);
                if next != axis.current {
                    axis.set_current(next);
                }
            }
            return;
        }

        // Coordinated monotonic fallback along (center_x, center_y, width, height) -> target.
        // Guaranteed to satisfy visibility because fraction == 1.0 equals target.
        let fraction = minimal_monotonic_value(0.0, 1.0, |fraction| {
            is_satisfied(Self::geometry_from_f64(
                lerp_endpoint(self.center_x.current, self.center_x.target, fraction),
                lerp_endpoint(self.center_y.current, self.center_y.target, fraction),
                lerp_endpoint(self.width.current, self.width.target, fraction),
                lerp_endpoint(self.height.current, self.height.target, fraction),
            ))
        });
        for axis in [
            &mut self.center_x,
            &mut self.center_y,
            &mut self.width,
            &mut self.height,
        ] {
            let next = lerp_endpoint(axis.current, axis.target, fraction);
            if next != axis.current {
                axis.set_current(next);
            }
        }
    }
}

fn lerp_endpoint(current: f64, target: f64, fraction: f64) -> f64 {
    if fraction == 1.0 {
        target
    } else {
        current + (target - current) * fraction
    }
}

/// Binary-searches `[current, target]` for a value satisfying `satisfies` (assuming
/// `satisfies(target)` is `true`), finding the closest one when `satisfies` is monotone.
fn minimal_monotonic_value(current: f64, target: f64, satisfies: impl Fn(f64) -> bool) -> f64 {
    let mut low = 0.0_f64;
    let mut high = 1.0_f64;
    for _ in 0..16 {
        let mid = (low + high) * 0.5;
        if satisfies(lerp_endpoint(current, target, mid)) {
            high = mid;
        } else {
            low = mid;
        }
    }
    lerp_endpoint(current, target, high)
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
    let target_origin = snap_device_pixel((axis.target - target_size * 0.5) as f32, scale_factor);
    let target_size_device = snap_device_pixel(target_size as f32, scale_factor).max(1.0);
    let target_end = target_origin + target_size_device;
    if target_end <= visible_min || target_origin >= visible_max {
        return;
    }

    let current_size = size_axis.current;
    let current_origin =
        snap_device_pixel((axis.current - current_size * 0.5) as f32, scale_factor);
    let current_size_device = snap_device_pixel(current_size as f32, scale_factor).max(1.0);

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
        let min_visible = visible_min + 1.0 - current_size_device;
        let max_visible = visible_max - 1.0;
        (min_origin, max_origin) = (
            max_origin.clamp(min_visible, max_visible),
            min_origin.clamp(min_visible, max_visible),
        );
    }

    let clamped_origin = current_origin.clamp(min_origin, max_origin);
    if clamped_origin == current_origin {
        return;
    }

    let is_visible = |center: f64, size: f64| {
        let origin = snap_device_pixel((center - size * 0.5) as f32, scale_factor);
        let size_device = snap_device_pixel(size as f32, scale_factor).max(1.0);
        origin + size_device > visible_min && origin < visible_max
    };

    let desired_center = clamped_origin as f64 / scale_factor as f64 + current_size * 0.5;
    let monotonic_center =
        desired_center.clamp(axis.current.min(axis.target), axis.current.max(axis.target));
    if is_visible(monotonic_center, current_size) {
        if monotonic_center != axis.current {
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
        if monotonic_center != axis.current {
            axis.set_current(monotonic_center);
        }
        if new_size != size_axis.current {
            size_axis.set_current(new_size);
        }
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

        fn simple(viewport_size: (f32, f32), scale_factor: f32, start: Bounds<Pixels>) -> Self {
            Self::new(
                viewport_size,
                f32::from(start.size.height),
                scale_factor,
                logical_position(0, 0),
                start,
            )
        }

        fn with_visible(mut self, bounds: (f32, f32, f32, f32)) -> Self {
            self.viewport.visible_bounds = rectangle(bounds.0, bounds.1, bounds.2, bounds.3);
            self
        }

        fn with_occluders(mut self, occluders: &[(f32, f32, f32, f32)]) -> Self {
            self.occluders = occluders
                .iter()
                .map(|&(x, y, width, height)| rectangle(x, y, width, height))
                .collect();
            self
        }

        fn check_trajectory(mut self, target: Bounds<Pixels>, step_millis: u64, label: &str) {
            let first = self.jump(1, 1, target, 0).expect("should animate");
            self.assert_not_covered(first, &format!("{label} frame 0"));
            self.assert_animates_uncovered(step_millis, label);
        }

        fn check_exit(mut self, target: Bounds<Pixels>, expected: (f32, f32), label: &str) {
            let frame = self.jump(12, 20, target, 0).expect("should animate");
            self.assert_not_covered(frame, label);
            assert_eq!(
                frame.origin,
                point(px(expected.0), px(expected.1)),
                "{label}"
            );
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

        fn jump(
            &mut self,
            row: u32,
            column: u32,
            target: Bounds<Pixels>,
            elapsed_millis: u64,
        ) -> Option<Bounds<Pixels>> {
            self.move_to(logical_position(row, column), target, elapsed_millis)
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
                (exposed, clipped.area().round() as usize, full_total)
            };

            let device_bounds =
                DeviceRect::from_geometry(CursorGeometry::from_bounds(bounds), scale_factor);
            let (exposed, clipped_total, full_total) = count_exposed(device_bounds);
            assert!(
                clipped_total > 0,
                "{context}: cursor {device_bounds:?} outside visible bounds {visible_device:?}"
            );
            let (target_exposed, target_clipped, target_full) = count_exposed(
                DeviceRect::from_geometry(CursorGeometry::from_bounds(self.target), scale_factor),
            );
            if target_clipped == target_full && target_full > 0 && target_exposed * 2 >= target_full
            {
                assert!(
                    exposed * 2 >= full_total,
                    "{context}: cursor {device_bounds:?} mostly hidden ({exposed}/{full_total} px exposed)"
                );
            } else if target_clipped > 0 && target_exposed * 2 >= target_clipped {
                assert!(
                    exposed * 2 >= clipped_total,
                    "{context}: cursor {device_bounds:?} mostly hidden ({exposed}/{clipped_total} visible px exposed)"
                );
            } else {
                assert!(
                    exposed > 0,
                    "{context}: visible cursor {device_bounds:?} completely covered"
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
        let mut harness =
            NoTrailHarness::simple((3800.0, 600.0), 1.0, rectangle(4.0, 0.0, 2.0, 8.0));
        let first_frame = harness
            .jump(0, 100, rectangle(2404.0, 0.0, 2.0, 8.0), 0)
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
        assert!(saw_tick && previous_x > first_frame.origin.x && !harness.state.active);

        // Sub-epsilon shifts stay synced on idle and active axes without disturbing velocity.
        let mut sync_harness =
            NoTrailHarness::simple((800.0, 600.0), 1.0, bounds_with_width(10.0, 0.0, 8.0));
        for step in 1..=3_u32 {
            let x = 10.0 + step as f32 * 0.006;
            sync_harness.jump(step, 0, bounds_with_width(x, step as f32 * 20.0, 8.0), 16);
            let AnimationMode::Rectangle(rect) = &sync_harness.state.mode else {
                panic!("expected rectangle mode");
            };
            assert!((rect.target_geometry().origin.x - x).abs() < 1e-5);
        }

        let mut active_spring = AxisSpring::default();
        active_spring.snap(0.0);
        active_spring.retarget(100.0, ANIMATION_LENGTH_SECONDS, true);
        active_spring.update(0.016);
        let velocity_before = active_spring.velocity;
        active_spring.sync_target(100.004);
        assert_eq!(
            (
                active_spring.target,
                active_spring.velocity,
                active_spring.animation_length
            ),
            (100.004, velocity_before, ANIMATION_LENGTH_SECONDS)
        );

        let mut sub_active_spring = AxisSpring::default();
        sub_active_spring.snap(0.0);
        sub_active_spring.retarget(0.25, ANIMATION_LENGTH_SECONDS, true);
        assert!(!sub_active_spring.update(0.0));

        let mut sub_epsilon_spring = AxisSpring::default();
        sub_epsilon_spring.snap(100.0);
        sub_epsilon_spring.retarget(100.0005, 0.125, true);
        let before_zero_tick = sub_epsilon_spring;
        assert!(!sub_epsilon_spring.update(0.0));
        assert_eq!(sub_epsilon_spring, before_zero_tick);

        for (start, mid, final_size, retarget_ms, test_height) in [
            (8.0_f32, 16.0, 8.0, 16_u64, false),
            (32.0, 8.0, 16.0, 28, false),
            (32.0, 8.0, 16.0, 28, true),
        ] {
            let make_rect = |x, dimension| {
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
            let mut harness = NoTrailHarness::simple((800.0, 600.0), 1.0, make_rect(0.0, start));
            harness.jump(0, 1, make_rect(32.0, mid), 0).unwrap();
            let mut previous = measure(harness.tick(retarget_ms).unwrap());
            harness.jump(0, 2, make_rect(40.0, final_size), 0).unwrap();
            let growing = px(final_size) >= previous;
            let (min_bound, max_bound) =
                (previous.min(px(final_size)), previous.max(px(final_size)));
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
                        "size overshot ({start}->{mid}->{final_size}, height={test_height})"
                    );
                    previous = current;
                }
            }
            assert!(saw_tick);
        }
    }

    #[test]
    fn no_trail_retargeting_one_axis_preserves_other_axis_trajectory() {
        let start = rectangle(16.0, 0.0, 2.0, 23.0);
        let mut y_base = NoTrailHarness::simple((800.0, 800.0), 1.0, start);
        y_base
            .jump(26, 2, rectangle(16.0, 598.0, 2.0, 23.0), 0)
            .unwrap();
        let baseline_y = [
            y_base.tick(33).unwrap().origin.y,
            y_base.tick(33).unwrap().origin.y,
            y_base.tick(33).unwrap().origin.y,
        ];
        for horizontal_offset in [16.0_f32, 17.0, 200.0] {
            for single_call in [false, true] {
                let mut harness = NoTrailHarness::simple((800.0, 800.0), 1.0, start);
                harness
                    .jump(26, 2, rectangle(16.0, 598.0, 2.0, 23.0), 0)
                    .unwrap();
                let first_y = if single_call {
                    harness
                        .jump(
                            26,
                            4,
                            rectangle(16.0 + horizontal_offset, 598.0, 2.0, 23.0),
                            33,
                        )
                        .unwrap()
                        .origin
                        .y
                } else {
                    let y = harness.tick(33).unwrap().origin.y;
                    harness
                        .jump(
                            26,
                            4,
                            rectangle(16.0 + horizontal_offset, 598.0, 2.0, 23.0),
                            0,
                        )
                        .unwrap();
                    y
                };
                assert_eq!(first_y, baseline_y[0]);
                assert_eq!(harness.tick(33).unwrap().origin.y, baseline_y[1]);
                assert_eq!(harness.tick(33).unwrap().origin.y, baseline_y[2]);
            }
        }

        let mut x_base = NoTrailHarness::simple((800.0, 800.0), 1.0, start);
        x_base
            .jump(0, 8, rectangle(64.0, 0.0, 2.0, 23.0), 0)
            .unwrap();
        let baseline_x = [
            x_base.tick(16).unwrap().origin.x,
            x_base.tick(16).unwrap().origin.x,
        ];
        for vertical_offset in [23.0_f32, 598.0] {
            let mut harness = NoTrailHarness::simple((800.0, 800.0), 1.0, start);
            harness
                .jump(0, 8, rectangle(64.0, 0.0, 2.0, 23.0), 0)
                .unwrap();
            assert_eq!(
                harness
                    .jump(26, 8, rectangle(64.0, vertical_offset, 2.0, 23.0), 16)
                    .unwrap()
                    .origin
                    .x,
                baseline_x[0]
            );
            assert_eq!(harness.tick(16).unwrap().origin.x, baseline_x[1]);
        }
    }

    #[test]
    fn no_trail_viewport_constraints_preserve_visibility_and_partial_targets() {
        // Off-screen block cursor clamps fully inside viewport rather than to a 1px sliver.
        let mut offscreen =
            NoTrailHarness::simple((800.0, 600.0), 1.0, bounds_with_width(-100.0, 0.0, 8.0));
        let frame = offscreen
            .jump(0, 20, bounds_with_width(160.0, 0.0, 8.0), 0)
            .unwrap();
        assert_eq!(frame.origin.x, px(0.0));
        offscreen.assert_not_covered(frame, "offscreen block frame 0");
        offscreen.assert_animates_uncovered(16, "offscreen block");

        // Scroll-only translation stays visible and settles when clamped.
        let mut scroll_harness = NoTrailHarness::simple((800.0, 600.0), 1.0, bounds(0.0, 0.0));
        scroll_harness.set_scroll(0.0, 40.0);
        scroll_harness.jump(29, 0, bounds(0.0, 540.0), 0).unwrap();
        for _ in 0..3 {
            scroll_harness.tick(16);
        }
        scroll_harness.set_scroll(0.0, 520.0);
        let frame = scroll_harness.jump(29, 0, bounds(0.0, 60.0), 16).unwrap();
        scroll_harness.assert_not_covered(frame, "scroll-only ScrollCursorTop");
        scroll_harness.set_scroll(0.0, 580.0);
        assert!(scroll_harness.jump(29, 0, bounds(0.0, 0.0), 16).is_none());

        // Post-advance velocity throw (preserving velocity across <= 8-cell short retarget) clamps
        // cleanly at x = 0 with zero backwards bounce for both full offscreen and 50% gutter throws.
        for (scroll_x, tick_millis) in [(67.0_f64, 16_u64), (63.0, 8)] {
            let mut throw_harness = NoTrailHarness::new(
                (800.0, 600.0),
                20.0,
                1.0,
                logical_position(0, 14),
                bounds_with_width(119.0, 0.0, 8.5),
            );
            throw_harness.jump(0, 7, bounds_with_width(59.5, 0.0, 8.5), 0);
            throw_harness.jump(0, 0, bounds_with_width(0.0, 0.0, 8.5), 16);
            throw_harness.jump(0, 8, bounds_with_width(67.98, 0.0, 8.5), 2);
            throw_harness.set_scroll(scroll_x, 0.0);
            let frame = throw_harness
                .jump(
                    0,
                    8,
                    bounds_with_width(67.98 - scroll_x as f32, 0.0, 8.5),
                    tick_millis,
                )
                .unwrap();
            assert!(frame.origin.x >= px(0.0));
            throw_harness.assert_not_covered(frame, "post-advance velocity throw");
            if let Some(next) = throw_harness.tick(8) {
                assert!(next.origin.x >= frame.origin.x - px(GEOMETRY_EPSILON));
            }
        }

        // Viewport containment: 1px-clipped target still clamps far-edge cursors fully inside the
        // viewport, and a 50%-overhanging cursor beside minimap/scrollbar clamps to 0% buried.
        let mut clipped_target =
            NoTrailHarness::simple((800.0, 600.0), 1.0, rectangle(509.0, 541.0, 8.0, 23.0))
                .with_visible((0.0, 42.0, 510.0, 500.0));
        let first = clipped_target
            .jump(1, 1, rectangle(-1.0, 200.0, 8.0, 23.0), 0)
            .unwrap();
        assert!(first.origin.x <= px(502.0) && first.origin.y <= px(519.0));
        clipped_target.assert_not_covered(first, "1px-clipped target viewport clamp");

        let mut minimap_overhang =
            NoTrailHarness::simple((800.0, 600.0), 1.0, rectangle(506.0, 200.0, 8.0, 23.0))
                .with_visible((0.0, 0.0, 510.0, 600.0));
        let first = minimap_overhang
            .jump(1, 1, rectangle(100.0, 200.0, 8.0, 23.0), 0)
            .unwrap();
        assert_eq!(first.origin.x, px(502.0));
        minimap_overhang.assert_not_covered(first, "50% minimap overhang viewport clamp");

        // Partially visible equal-width target is not shifted.
        let mut equal_width =
            NoTrailHarness::simple((800.0, 600.0), 1.0, bounds_with_width(-4.0, 0.0, 8.0));
        assert_eq!(
            equal_width
                .jump(1, 0, bounds_with_width(-4.0, 20.0, 8.0), 0)
                .unwrap()
                .origin
                .x,
            px(-4.0)
        );

        // Growing & narrowing cursors near viewport edges stay visible and monotonic in center_x.
        for (scale, start, target, check_right_edge, label) in [
            (
                1.0_f32,
                rectangle(-8.0, 0.0, 8.0, 23.0),
                rectangle(-16.0, 200.0, 24.0, 23.0),
                true,
                "unchanged center_x growing at viewport edge",
            ),
            (
                1.2,
                rectangle(-72.77, 0.0, 2.0, 23.0),
                rectangle(-7.604, 0.0, 8.0, 23.0),
                true,
                "fractional 1.2x growing peeking 1dp",
            ),
            (
                1.2,
                rectangle(-72.77, 0.0, 2.0, 23.0),
                rectangle(-12.0, 200.0, 16.0, 23.0),
                true,
                "fractional 1.2x growing multi-frame",
            ),
            (
                1.0,
                bounds_with_width(-2.0, 0.0, 16.0),
                bounds_with_width(0.0, 20.0, 8.0),
                false,
                "narrowing left edge",
            ),
            (
                1.0,
                bounds_with_width(786.0, 0.0, 16.0),
                bounds_with_width(792.0, 20.0, 8.0),
                false,
                "narrowing right edge",
            ),
            (
                1.0,
                bounds_with_width(-10.0, 0.0, 16.0),
                bounds_with_width(-4.0, 20.0, 8.0),
                false,
                "narrowing partially clipped left",
            ),
        ] {
            let mut harness = NoTrailHarness::simple((800.0, 600.0), scale, start);
            let (start_center, target_center) = (start.center().x, target.center().x);
            let moving_right = target_center >= start_center;
            let (min_center, max_center) = (
                start_center.min(target_center),
                start_center.max(target_center),
            );
            let first = harness.jump(1, 0, target, 0);
            let mut previous_center = first.map_or(target_center, |frame| frame.center().x);
            let mut previous_right = first.map_or(target.right(), |frame| frame.right());
            if let Some(frame) = first {
                harness.assert_not_covered(frame, &format!("{label} frame 0"));
                assert!(
                    previous_center >= min_center - px(GEOMETRY_EPSILON)
                        && previous_center <= max_center + px(GEOMETRY_EPSILON),
                    "{label} frame 0 overshot [{min_center:?}, {max_center:?}]: {previous_center:?}"
                );
            }
            for step in 1..=30 {
                let Some(frame) = harness.tick(16) else {
                    break;
                };
                harness.assert_not_covered(frame, &format!("{label} step {step}"));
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
                    "{label} step {step} bounced: prev={previous_center:?}, cur={current_center:?}"
                );
                if check_right_edge {
                    assert!(frame.right() >= previous_right - px(GEOMETRY_EPSILON));
                }
                previous_center = current_center;
                previous_right = frame.right();
            }
            assert!(!harness.state.active, "{label}: did not settle");
        }

        // Corner (width, height) shrinking with empty occluders stays >=50% exposed.
        NoTrailHarness::simple((200.0, 200.0), 1.0, rectangle(160.0, 160.0, 32.0, 32.0))
            .check_trajectory(rectangle(192.0, 192.0, 8.0, 8.0), 16, "corner shrink");

        // Oversized cursor shrinking into a narrow pane maximizes viewport coverage and uses
        // single-axis (center_x, width) fallback without snapping the unoccluded vertical axis.
        for (pane_width, target_x, expect_unshrunk, label) in [
            (24.0_f32, 8.0_f32, true, "oversized cursor 24px pane"),
            (10.0, 1.0, false, "oversized cursor 10px pane"),
        ] {
            let mut oversized =
                NoTrailHarness::simple((pane_width, 600.0), 1.0, rectangle(-40.0, 0.0, 32.0, 23.0));
            let first = oversized
                .jump(1, 1, rectangle(target_x, 400.0, 8.0, 23.0), 0)
                .unwrap();
            assert_eq!(first.origin.y, px(0.0), "{label}: Y should not snap");
            if expect_unshrunk {
                assert_eq!(first.size.width, px(32.0));
                assert_eq!(first.origin.x, px(-8.0));
            }
            oversized.assert_not_covered(first, &format!("{label} frame 0"));
            oversized.assert_animates_uncovered(16, label);
        }

        // Exact f64 center round-trip preserves half-pixel ties at 1.5x (0 occluders).
        let mut round_trip_viewport =
            NoTrailHarness::simple((16.0, 300.0), 1.5, rectangle(-10.0, 0.0, 2.0, 23.0));
        let first = round_trip_viewport
            .jump(1, 1, rectangle(23.5_f32 / 1.5, 100.0, 2.0, 23.0), 0)
            .unwrap();
        round_trip_viewport.assert_not_covered(first, "1.5x round-trip frame 0");
        round_trip_viewport.assert_animates_uncovered(16, "1.5x round-trip");

        // 1-ULP step (< f32::EPSILON) on an active axis across a 1.75x half-pixel viewport edge.
        let half = -1.5_f32 / 1.75;
        let viewport_1_75 =
            NoTrailHarness::simple((400.0, 600.0), 1.75, rectangle(0.0, 0.0, 1.0, 23.0)).viewport;
        let mut ulp_rect = RectangleAnimation::default();
        ulp_rect.snap(CursorGeometry::from_bounds(rectangle(
            half.next_down(),
            0.0,
            1.0,
            23.0,
        )));
        ulp_rect.retarget(CursorGeometry::from_bounds(rectangle(
            half, 200.0, 1.0, 23.0,
        )));
        ulp_rect.center_x.current = half.next_down() as f64 + 0.5;
        ulp_rect.constrain(viewport_1_75, &Occluders::default());
        assert_eq!(ulp_rect.current_geometry().origin.x, half);
        assert_eq!(ulp_rect.current_geometry().origin.y, 0.0);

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
            let mut harness = NoTrailHarness::simple(
                (
                    f32::from(full_bounds.size.width),
                    f32::from(full_bounds.size.height),
                ),
                1.0,
                start,
            );
            harness.viewport.visible_bounds = inset_bounds;
            let first_frame = harness.jump(0, 10, target, 0).unwrap();
            harness.assert_not_covered(first_frame, "inset frame 0");
            harness.viewport.visible_bounds = full_bounds;
            let next_frame = harness.tick(16).expect("removing inset should not snap");
            harness.assert_not_covered(next_frame, "after inset removed");
        }
    }

    #[test]
    fn no_trail_occluders_merge_handle_clipped_edges_and_diagonal_escapes() {
        let rect = rectangle;

        // Occluders snap edges identically to GPUI `paint_quad` (1.25x: y=10.7, h=10.7 -> 13..27).
        let mut edge_snapped = NoTrailHarness::new(
            (400.0, 200.0),
            20.0,
            1.25,
            logical_position(0, 0),
            rect(50.0, 20.8, 8.0, 0.8),
        )
        .with_occluders(&[(0.0, 10.7, 400.0, 10.7)]);
        let frame = edge_snapped
            .jump(2, 0, rect(50.0, 60.0, 8.0, 0.8), 0)
            .unwrap();
        edge_snapped.assert_not_covered(frame, "1.25x edge-snapped occluder frame 0");
        assert!(frame.origin.y >= px(21.6) - px(GEOMETRY_EPSILON));

        // Full-trajectory uncovered checks: stacked bands, clipped edges, animating size,
        // 2-occluder 4D coordinated fallback, sub-GEOMETRY_EPSILON exits, inline Near & gaps.
        NoTrailHarness::simple((800.0, 400.0), 1.0, bounds(10.0, 0.0))
            .with_occluders(&[(0.0, 60.0, 800.0, 40.0), (0.0, 20.0, 800.0, 40.0)])
            .check_trajectory(bounds(10.0, 120.0), 16, "stacked vertical");
        NoTrailHarness::simple((800.0, 400.0), 1.0, rect(100.0, 50.0, 8.0, 20.0))
            .with_occluders(&[(160.0, 0.0, 40.0, 300.0), (120.0, 0.0, 40.0, 300.0)])
            .check_trajectory(rect(220.0, 50.0, 8.0, 20.0), 16, "stacked horizontal");
        NoTrailHarness::simple((400.0, 300.0), 1.2, rect(396.0, 67.0, 16.0, 23.0))
            .with_visible((40.0, 42.0, 360.0, 258.0))
            .with_occluders(&[(0.0, 100.0, 400.0, 80.0)])
            .check_trajectory(rect(387.0, 200.0, 16.0, 23.0), 16, "right clipped");
        NoTrailHarness::simple((400.0, 300.0), 1.2, rect(237.0, 334.0, 16.0, 23.0))
            .with_occluders(&[(4.0, 266.0, 392.0, 35.0)])
            .check_trajectory(rect(388.0, 284.0, 8.0, 23.0), 16, "bottom clipped");
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(210.0, 50.0, 2.0, 23.0))
            .with_occluders(&[(202.0, 0.0, 198.0, 300.0)])
            .check_trajectory(rect(200.0, 50.0, 16.0, 23.0), 16, "growing bar->block");
        NoTrailHarness::simple((200.0, 300.0), 1.0, rect(160.0, 50.0, 32.0, 23.0))
            .with_occluders(&[(100.0, 0.0, 92.0, 300.0)])
            .check_trajectory(
                rect(192.0, 50.0, 8.0, 23.0),
                16,
                "shrinking width + occluder",
            );
        NoTrailHarness::simple((400.0, 342.0), 1.5, rect(118.0, 32.0, 2.0, 22.667))
            .with_visible((0.0, 42.0, 400.0, 300.0))
            .with_occluders(&[(0.0, 48.667, 392.0, 44.0)])
            .check_trajectory(rect(22.667, 44.0, 8.0, 2.0), 16, "1.5x shrinking height");
        NoTrailHarness::simple((400.0, 192.0), 1.0, rect(-34.85, 95.21, 2.0, 23.0))
            .with_visible((0.0, 42.0, 400.0, 150.0))
            .with_occluders(&[(0.0, 75.0, 400.0, 20.0), (0.0, 100.0, 400.0, 44.0)])
            .check_trajectory(
                rect(370.80, 95.21, 2.0, 2.0),
                16,
                "shrinking around clean gap",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(150.0, 20.0, 2.0, 23.0))
            .with_occluders(&[(0.0, 0.0, 160.0, 300.0), (160.0, 0.0, 240.0, 100.0)])
            .check_trajectory(
                rect(150.0, 150.0, 16.0, 23.0),
                16,
                "2-occluder bar->block 4D",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(205.0, 10.0, 8.0, 2.0))
            .with_occluders(&[(0.0, 174.0, 250.0, 126.0), (200.0, 0.0, 200.0, 172.0)])
            .check_trajectory(
                rect(300.0, 164.0, 16.0, 16.0),
                16,
                "2-occluder underline->block 4D",
            );
        NoTrailHarness::simple((400.0, 500.0), 1.5, rect(100.0, 10.0, 2.0, 23.0))
            .with_occluders(&[(100.0, 450.0, 300.0, 50.0)])
            .check_trajectory(rect(99.0, 450.0, 2.0, 23.0), 16, "1.5x integer small exit");
        NoTrailHarness::simple((400.0, 500.0), 1.0, rect(99.501, 10.0, 2.0, 23.0))
            .with_occluders(&[(100.0, 450.0, 300.0, 50.0)])
            .check_trajectory(rect(99.499, 450.0, 2.0, 23.0), 16, "1.0x sub-epsilon exit");
        NoTrailHarness::simple((800.0, 600.0), 1.0, rect(380.0, 0.0, 2.0, 23.0))
            .with_occluders(&[(100.0, 23.0, 300.0, 23.0)])
            .check_trajectory(rect(80.0, 23.0, 2.0, 23.0), 16, "inline near");
        NoTrailHarness::simple((800.0, 600.0), 1.0, rect(50.0, 23.0, 2.0, 23.0))
            .with_occluders(&[(4.0, 50.0, 792.0, 38.0), (0.0, 92.0, 800.0, 115.0)])
            .check_trajectory(rect(50.0, 253.0, 2.0, 23.0), 30, "header + block gap");
        // Sub-pixel starting size (0.4px -> 0dp) grows into visibility instead of returning early.
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 50.0, 0.4, 23.0)).check_trajectory(
            rect(50.0, 200.0, 8.0, 23.0),
            16,
            "sub-pixel starting width",
        );

        // Exact f64 center round-trip preserves 1.0x half-pixel tie at occluder edge (8.4px block at 12.5).
        NoTrailHarness::simple((450.0, 300.0), 1.0, rect(100.0, 0.0, 8.4, 23.0))
            .with_occluders(&[(13.0, 0.0, 400.0, 300.0)])
            .check_trajectory(
                rect(12.5, 100.0, 8.4, 23.0),
                16,
                "1.0x f64 round-trip occluder",
            );

        // 1-ULP step (< f32::EPSILON) on an active axis exits occluder horizontally without moving Y.
        let ulp_harness = NoTrailHarness::simple((400.0, 300.0), 1.0, rect(-0.5, 0.0, 1.0, 23.0))
            .with_visible((-10.0, 0.0, 410.0, 300.0))
            .with_occluders(&[(0.0, 0.0, 400.0, 40.0)]);
        let ulp_occluders = Occluders::new(
            ulp_harness.viewport.visible_bounds,
            &ulp_harness.occluders,
            1.0,
        );
        let mut ulp_rect = RectangleAnimation::default();
        ulp_rect.snap(CursorGeometry::from_bounds(rect(-0.5, 0.0, 1.0, 23.0)));
        ulp_rect.retarget(CursorGeometry::from_bounds(rect(
            (-0.5_f32).next_down(),
            100.0,
            1.0,
            23.0,
        )));
        ulp_rect.center_x.current = 0.0;
        ulp_rect.constrain(ulp_harness.viewport, &ulp_occluders);
        assert_eq!(ulp_rect.current_geometry().origin.x, (-0.5_f32).next_down());
        assert_eq!(ulp_rect.current_geometry().origin.y, 0.0);

        // Strict single-call & dt=0 idempotency of constrain(): partially-clipped target +
        // occluder, oversized cursor + occluder, and size-shrinking unlocking a post-occluder
        // viewport clamp must all reach a fixed point in one call.
        for (
            scale,
            viewport_size,
            visible_override,
            occluders,
            start,
            target,
            expected_bounds,
            label,
        ) in [
            (
                1.0_f32,
                (800.0, 600.0),
                None,
                &[(100.0, 500.0, 700.0, 96.0)][..],
                rect(104.0, 592.0, 2.0, 24.0),
                rect(95.0, 590.0, 20.0, 12.0),
                None,
                "clipped target + occluder idempotency",
            ),
            (
                1.0,
                (16.0, 600.0),
                None,
                &[(0.0, 0.0, 9.0, 600.0)][..],
                rect(20.0, -10.0, 32.0, 23.0),
                rect(9.0, -10.0, 6.0, 23.0),
                None,
                "oversized cursor + occluder idempotency",
            ),
            (
                1.75,
                (800.0, 120.0),
                Some((0.0, 50.35, 728.86, 8.87)),
                &[][..],
                rect(-4.0363, 83.3474, 8.5, 20.0),
                rect(399.7721, 58.6199, 16.0, 0.4),
                None,
                "1.75x size-shrinking post-occluder viewport clamp idempotency",
            ),
            (
                1.0,
                (400.0, 400.0),
                None,
                &[(3.0, 396.0, 9.0, 4.0)][..],
                rect(-4.0, 396.0, 8.0, 8.0),
                rect(393.0, 200.0, 8.0, 8.0),
                Some(rect(0.0, 392.0, 8.0, 8.0)),
                "Y clamp unlocking X clamp needs a second viewport pass",
            ),
        ] {
            let mut harness =
                NoTrailHarness::simple(viewport_size, scale, start).with_occluders(occluders);
            if let Some(visible) = visible_override {
                harness = harness.with_visible(visible);
            }
            let prepared =
                Occluders::new(harness.viewport.visible_bounds, &harness.occluders, scale);
            let mut direct = RectangleAnimation::default();
            direct.snap(CursorGeometry::from_bounds(start));
            direct.retarget(CursorGeometry::from_bounds(target));
            direct.constrain(harness.viewport, &prepared);
            let after_once = direct;
            if let Some(expected) = expected_bounds {
                assert_eq!(after_once.current_bounds(), expected, "{label}");
            }
            direct.constrain(harness.viewport, &prepared);
            assert_eq!(
                direct, after_once,
                "{label}: single-call constrain not idempotent"
            );

            let first = harness.jump(1, 1, target, 0).expect("should animate");
            harness.assert_not_covered(first, &format!("{label} frame 0"));
            let AnimationMode::Rectangle(after_first) = harness.state.mode else {
                panic!("expected rectangle mode");
            };
            let second = harness.tick(0).expect("should remain active at dt=0");
            let AnimationMode::Rectangle(after_second) = harness.state.mode else {
                panic!("expected rectangle mode");
            };
            assert_eq!(second, first, "{label}: frame changed on dt=0 re-entry");
            assert_eq!(
                after_second, after_first,
                "{label}: internal animation state ratcheted on dt=0 re-entry"
            );
            harness.assert_animates_uncovered(16, label);
        }

        // A dt=0 re-render after several frames must not snap a sub-epsilon residual on one axis
        // and thereby change the occluder resolution of the painted rectangle.
        let mut reentry = NoTrailHarness::simple((200.0, 200.0), 1.0, rect(20.0, 27.0, 8.0, 6.0))
            .with_occluders(&[(0.0, 20.0, 59.0, 180.0), (59.0, 21.0, 200.0, 180.0)]);
        reentry
            .jump(1, 1, rect(170.0, 16.4998, 8.0, 9.5003), 0)
            .expect("should animate");
        let mut last_frame = None;
        for _ in 0..6 {
            last_frame = reentry.tick(16);
        }
        let last_frame = last_frame.expect("should still be animating after six frames");
        let AnimationMode::Rectangle(before_reentry) = reentry.state.mode else {
            panic!("expected rectangle mode");
        };
        let reentered_frame = reentry.tick(0).expect("should remain active at dt=0");
        let AnimationMode::Rectangle(after_reentry) = reentry.state.mode else {
            panic!("expected rectangle mode");
        };
        assert_eq!(reentered_frame, last_frame);
        assert_eq!(after_reentry, before_reentry);

        // Diagonal move across a partial-width occluder exits horizontally without snapping Y.
        for (target_y, max_intermediate_y) in [(150.0_f32, 149.0_f32), (185.0, 180.0)] {
            let mut diagonal =
                NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 140.0, 8.0, 23.0))
                    .with_occluders(&[(100.0, 100.0, 100.0, 100.0)]);
            diagonal
                .jump(6, 30, rect(250.0, target_y, 8.0, 23.0), 0)
                .unwrap();
            let next_frame = diagonal.tick(33).unwrap();
            diagonal.assert_not_covered(next_frame, "diagonal partial occluder");
            assert!(next_frame.origin.y < px(max_intermediate_y));
        }

        // Exact frame-0 exit selection: multi-occluder ranking, disjoint spans & 4-direction >50% threshold.
        NoTrailHarness::simple((400.0, 350.0), 1.0, rect(102.0, 20.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 0.0, 14.0, 250.0)])
            .check_exit(
                rect(220.0, 280.0, 8.0, 23.0),
                (114.0, 20.0),
                "tall narrow vertical",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(150.0, 150.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 100.0, 100.0, 100.0)])
            .check_exit(
                rect(250.0, 190.0, 8.0, 23.0),
                (200.0, 150.0),
                "full_clear tie-break",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 0.0, 8.0, 23.0))
            .with_occluders(&[(0.0, 0.0, 400.0, 5.0), (0.0, 18.0, 400.0, 5.0)])
            .check_exit(
                rect(50.0, 100.0, 8.0, 23.0),
                (50.0, 0.0),
                "union_area disjoint spans <= 50%",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 0.0, 8.0, 23.0))
            .with_occluders(&[(0.0, 0.0, 400.0, 6.0), (0.0, 17.0, 400.0, 6.0)])
            .check_exit(
                rect(50.0, 100.0, 8.0, 23.0),
                (50.0, 6.0),
                "union_area disjoint spans > 50%",
            );
        NoTrailHarness::simple((400.0, 350.0), 1.0, rect(110.0, 150.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 100.0, 50.0, 100.0), (100.0, 200.0, 90.0, 100.0)])
            .check_exit(
                rect(250.0, 320.0, 8.0, 23.0),
                (150.0, 150.0),
                "genuine L-shaped",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 105.0, 2.0, 23.0))
            .with_occluders(&[(0.0, 100.0, 400.0, 60.0), (40.0, 100.0, 20.0, 30.0)])
            .check_exit(
                rect(250.0, 200.0, 2.0, 23.0),
                (50.0, 160.0),
                "narrow-inside-wide",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(150.0, 110.0, 8.0, 23.0))
            .with_occluders(&[(0.0, 100.0, 200.0, 50.0), (0.0, 150.0, 200.0, 150.0)])
            .check_exit(
                rect(196.0, 250.0, 8.0, 23.0),
                (196.0, 110.0),
                "stacked preserves Y",
            );
        NoTrailHarness::simple((400.0, 400.0), 1.0, rect(110.0, 110.0, 10.0, 20.0))
            .with_occluders(&[
                (100.0, 100.0, 40.0, 30.0),
                (100.0, 130.0, 40.0, 30.0),
                (140.0, 110.0, 6.0, 20.0),
            ])
            .check_exit(
                rect(250.0, 250.0, 10.0, 20.0),
                (146.0, 110.0),
                "hidden_ratio tie-break",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 89.0, 2.0, 23.0))
            .with_occluders(&[(0.0, 100.0, 400.0, 50.0)])
            .check_exit(
                rect(50.0, 220.0, 2.0, 23.0),
                (50.0, 150.0),
                "down >50% exits",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 88.0, 2.0, 23.0))
            .with_occluders(&[(0.0, 100.0, 400.0, 50.0)])
            .check_exit(
                rect(50.0, 220.0, 2.0, 23.0),
                (50.0, 88.0),
                "down <=50% stays",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(50.0, 138.0, 2.0, 23.0))
            .with_occluders(&[(0.0, 100.0, 400.0, 50.0)])
            .check_exit(rect(50.0, 20.0, 2.0, 23.0), (50.0, 77.0), "up >50% exits");
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(97.0, 50.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 0.0, 50.0, 300.0)])
            .check_exit(
                rect(240.0, 50.0, 8.0, 23.0),
                (150.0, 50.0),
                "right >50% exits",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(96.0, 50.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 0.0, 50.0, 300.0)])
            .check_exit(
                rect(240.0, 50.0, 8.0, 23.0),
                (96.0, 50.0),
                "right <=50% stays",
            );
        NoTrailHarness::simple((400.0, 300.0), 1.0, rect(145.0, 50.0, 8.0, 23.0))
            .with_occluders(&[(100.0, 0.0, 50.0, 300.0)])
            .check_exit(rect(20.0, 50.0, 8.0, 23.0), (92.0, 50.0), "left >50% exits");

        // Block cursor protruding 1px past an occluder's right edge still exits vertically.
        let mut partial_cross =
            NoTrailHarness::simple((985.0, 600.0), 1.0, rect(974.0, 46.0, 8.0, 23.0));
        partial_cross.occluders = (0..5)
            .map(|index| rect(4.0, (index * 3) as f32 * 23.0 + 4.0, 977.0, 38.0))
            .collect();
        for step in 1..5 {
            let frame = partial_cross
                .jump(
                    step * 3 + 2,
                    120,
                    rect(974.0, (step * 3 + 2) as f32 * 23.0, 8.0, 23.0),
                    33,
                )
                .unwrap();
            partial_cross.assert_not_covered(frame, &format!("partial cross step {step}"));
        }
    }

    #[test]
    fn toggling_trail_switches_animation_mode() {
        let now = Instant::now();
        let mut state = CursorAnimationState::default();
        let test_viewport = viewport(0.0);
        let no_occluders = Occluders::default();
        let step =
            |state: &mut CursorAnimationState, column: u32, x: f32, trail: bool, millis: u64| {
                state.update(
                    logical_position(0, column),
                    bounds(x, 0.0),
                    test_viewport,
                    &no_occluders,
                    trail,
                    now + Duration::from_millis(millis),
                )
            };

        assert!(step(&mut state, 0, 0.0, false, 0).is_none());
        assert!(matches!(
            step(&mut state, 10, 100.0, false, 0),
            Some(AnimatedCursor::Rectangle(_))
        ));
        // Mid-animation toggles snap cleanly in both directions; idle toggles convert mode.
        assert!(step(&mut state, 10, 100.0, true, 16).is_none());
        assert!(matches!(
            step(&mut state, 20, 200.0, true, 32),
            Some(AnimatedCursor::Trail(_))
        ));
        assert!(step(&mut state, 20, 200.0, false, 48).is_none());
        let Some(AnimatedCursor::Trail(corners)) = step(&mut state, 30, 300.0, true, 64) else {
            panic!("expected trail animation after idle false->true toggle");
        };
        assert_eq!(corners[0].x, px(200.0));
        for frame in 1..=30 {
            if step(&mut state, 30, 300.0, true, 64 + frame * 16).is_none() {
                break;
            }
        }
        assert!(!state.active);
        let Some(AnimatedCursor::Rectangle(frame)) = step(&mut state, 40, 400.0, false, 600) else {
            panic!("expected rectangle animation after idle true->false toggle");
        };
        assert_eq!(frame.origin.x, px(300.0));
    }

    #[test]
    fn device_rect_content_mask_within_matches_visible_device_pixels() {
        for (scale, target, parent) in [
            (
                1.5_f32,
                DeviceRect::from_geometry(
                    CursorGeometry::from_bounds(rectangle(55.0, 1.0, 9.0, 24.0)),
                    1.5,
                ),
                rectangle(63.25, 0.0, 100.0, 48.0),
            ),
            (
                1.2,
                DeviceRect::from_geometry(
                    CursorGeometry::from_bounds(rectangle(52.5, 14.0, 8.0, 24.0)),
                    1.2,
                ),
                rectangle(0.0, 0.0, 800.0, 600.0),
            ),
            (
                1.75,
                DeviceRect::from_geometry(
                    CursorGeometry::from_bounds(rectangle(58.857143, 14.0, 8.0, 24.0)),
                    1.75,
                ),
                rectangle(0.0, 0.0, 800.0, 600.0),
            ),
            (
                1.75,
                DeviceRect::from_geometry(
                    CursorGeometry::from_bounds(rectangle(53.664465, 14.0, 8.0, 24.0)),
                    1.75,
                ),
                rectangle(56.0, 14.0, 50.0, 24.0),
            ),
            // Right-edge flush with parent_end where `start + (end - start)` rounds down by 1 ULP
            // or across a binade boundary; nudging `start` within `visible_start` recovers the exact mask.
            (
                1.5,
                DeviceRect {
                    left: 7.0,
                    top: 0.0,
                    right: 22.0,
                    bottom: 36.0,
                },
                rectangle(0.0, 0.0, 14.000001, 100.0),
            ),
            (
                1.25,
                DeviceRect {
                    left: 6.0,
                    top: 0.0,
                    right: 27.0,
                    bottom: 30.0,
                },
                rectangle(0.0, 0.0, 20.8000011, 100.0),
            ),
            (
                1.75,
                DeviceRect {
                    left: 8.0,
                    top: 0.0,
                    right: 23.0,
                    bottom: 42.0,
                },
                rectangle(0.0, 0.0, 12.5714293, 100.0),
            ),
            (
                1.0,
                DeviceRect {
                    left: -1.0,
                    top: 0.0,
                    right: 128.0,
                    bottom: 24.0,
                },
                rectangle(-1.99999237, 0.0, 129.0, 100.0),
            ),
            // `start + deficit` crosses into pixel 0 (`-0.25 + 0.25 == 0.0`); bisecting inside
            // pixel -1 still finds an exact logical mask covering [-1, 12582912).
            (
                3.0,
                DeviceRect {
                    left: -1.0,
                    top: 0.0,
                    right: 12_582_912.0,
                    bottom: 50.0,
                },
                rectangle(-0.25, 0.0, 4_194_304.5, 100.0),
            ),
        ] {
            let expected = target.intersect(DeviceRect::from_cover(parent, scale));
            assert!(!expected.is_empty());
            let DeviceContentMask::Clip(mask) = target.content_mask_within(parent, scale) else {
                panic!("expected exact Clip content mask for scale={scale}");
            };
            let covered = DeviceRect::from_cover(mask.intersect(&parent), scale);
            assert_eq!(covered, expected, "scale={scale}");
        }

        let rect = DeviceRect::from_edges(rectangle(55.0, 0.0, 9.0, 24.0), 1.5);
        assert_eq!(
            rect.content_mask_within(rectangle(57.0, 2.0, 4.0, 10.0), 1.5),
            DeviceContentMask::Parent
        );
        assert_eq!(
            rect.content_mask_within(rectangle(100.0, 0.0, 20.0, 24.0), 1.5),
            DeviceContentMask::Empty
        );
        assert_eq!(
            rect.content_mask_within(rectangle(0.0, 0.0, 100.0, 100.0), 0.0),
            DeviceContentMask::Empty
        );
        assert_eq!(
            rect.content_mask_within(rectangle(0.0, 0.0, 100.0, 100.0), f32::NAN),
            DeviceContentMask::Empty
        );
        assert_eq!(
            rect.content_mask_within(rectangle(f32::NAN, 0.0, 100.0, 100.0), 1.0),
            DeviceContentMask::Empty
        );
        let nan_rect = DeviceRect {
            left: f32::NAN,
            top: 10.0,
            right: 90.0,
            bottom: 20.0,
        };
        assert!(nan_rect.intersect(rect).is_empty());
        assert!(rect.intersect(nan_rect).is_empty());
        assert_eq!(
            nan_rect.content_mask_within(rectangle(0.0, 0.0, 100.0, 100.0), 1.0),
            DeviceContentMask::Empty
        );
        // Zero device pixel at tiny scale must return immediately without walking subnormals.
        assert_eq!(logical_at_or_above_device_pixel(0.0, 1e-6), 0.0);
        assert_eq!(logical_at_or_below_device_pixel(0.0, 1e-6), 0.0);
    }
}
