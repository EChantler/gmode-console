//! Rock Dodge: the whole game state (it's what `state.json` keeps across a gmode restart) and its rules.

use raylib::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const WIDTH: i32 = 640;
pub const HEIGHT: i32 = 480;
const SHIP_Y: f32 = HEIGHT as f32 - 50.0;
const SHIP_W: f32 = 48.0;
const SHIP_SPEED: f32 = 360.0;
const LIVES: u32 = 3;

#[derive(Clone, Serialize, Deserialize)]
struct Rock {
    x: f32,
    y: f32,
    r: f32,
    speed: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Game {
    /// Rocks dodged in this run.
    score: u32,
    /// The best score of any run: the part a restart must not lose.
    best: u32,
    lives: u32,
    ship_x: f32,
    rocks: Vec<Rock>,
    /// Seconds until the next rock.
    spawn_in: f32,
    /// How long this run has lasted: rocks fall faster and come sooner as it grows.
    age: f32,
    /// Seconds of invulnerability after a hit.
    grace: f32,
    seed: u64,
}

impl Default for Game {
    fn default() -> Self {
        Game {
            score: 0,
            best: 0,
            lives: LIVES,
            ship_x: WIDTH as f32 / 2.0,
            rocks: Vec::new(),
            spawn_in: 0.5,
            age: 0.0,
            grace: 0.0,
            seed: 0x2545_F491_4F6C_DD1D,
        }
    }
}

impl Game {
    /// The saved game, or a fresh one when there's none or it can't be read.
    pub fn load(path: &Path) -> Game {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(path, text);
        }
    }

    /// A number in 0..1 (xorshift).
    fn rand(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed >> 40) as f32 / (1u64 << 24) as f32
    }

    /// `steer` is -1 (left), 0 or 1 (right); `restart` is Space.
    pub fn update(&mut self, dt: f32, steer: f32, restart: bool) {
        if self.lives == 0 {
            if restart {
                *self = Game {
                    best: self.best,
                    seed: self.seed,
                    ..Game::default()
                };
            }
            return;
        }
        self.age += dt;
        self.grace = (self.grace - dt).max(0.0);
        self.ship_x = (self.ship_x + steer * SHIP_SPEED * dt)
            .clamp(SHIP_W / 2.0, WIDTH as f32 - SHIP_W / 2.0);

        self.spawn_in -= dt;
        if self.spawn_in <= 0.0 {
            let (r, x, v) = (12.0 + self.rand() * 18.0, self.rand(), self.rand());
            self.rocks.push(Rock {
                x: r + x * (WIDTH as f32 - 2.0 * r),
                y: -r,
                r,
                speed: 120.0 + v * 120.0 + self.age * 4.0,
            });
            self.spawn_in = (0.8 - self.age * 0.01).max(0.25);
        }

        let (ship_x, mut hit, mut dodged) = (self.ship_x, false, 0);
        for rock in &mut self.rocks {
            rock.y += rock.speed * dt;
            let (dx, dy) = (rock.x - ship_x, rock.y - SHIP_Y);
            if dx.abs() < rock.r + SHIP_W / 2.0 - 6.0 && dy.abs() < rock.r + 14.0 {
                hit = true;
                rock.y = HEIGHT as f32 + rock.r; // gone
            } else if rock.y > HEIGHT as f32 + rock.r {
                dodged += 1;
            }
        }
        self.rocks.retain(|r| r.y <= HEIGHT as f32 + r.r);
        self.score += dodged;
        self.best = self.best.max(self.score);
        if hit && self.grace == 0.0 {
            self.lives -= 1;
            self.grace = 1.0;
        }
    }

    pub fn draw(&self, d: &mut RaylibDrawHandle) {
        d.clear_background(Color::new(18, 22, 38, 255));
        for rock in &self.rocks {
            d.draw_circle(
                rock.x as i32,
                rock.y as i32,
                rock.r,
                Color::new(150, 140, 130, 255),
            );
        }
        // blinks while invulnerable
        if self.lives > 0 && (self.grace * 10.0) as i32 % 2 == 0 {
            let (x, y) = (self.ship_x as i32, SHIP_Y as i32);
            d.draw_triangle(
                Vector2::new(x as f32, (y - 20) as f32),
                Vector2::new((x - 24) as f32, (y + 16) as f32),
                Vector2::new((x + 24) as f32, (y + 16) as f32),
                Color::new(255, 110, 200, 255),
            );
        }
        d.draw_text(
            &format!("score {}   best {}", self.score, self.best),
            16,
            12,
            24,
            Color::RAYWHITE,
        );
        for i in 0..self.lives {
            d.draw_circle(
                WIDTH - 24 - 26 * i as i32,
                24,
                9.0,
                Color::new(255, 90, 110, 255),
            );
        }
        if self.lives == 0 {
            d.draw_text(
                "game over",
                WIDTH / 2 - 90,
                HEIGHT / 2 - 30,
                40,
                Color::RAYWHITE,
            );
            d.draw_text(
                "Space to play again",
                WIDTH / 2 - 100,
                HEIGHT / 2 + 20,
                20,
                Color::LIGHTGRAY,
            );
        }
    }
}
