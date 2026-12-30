//! Decides what a request leaves out once a chat outgrows the model, so that requests stay
//! append-only in between (#155): provider prompt caches match an exact prefix, and newer
//! Anthropic models bind their reasoning to it.
//!
//! A **trim point** is a user message at which the chat was over a limit. It frees a third of
//! the room rather than just enough, so the next ones are far apart: first long tool results
//! and text attachments are shortened and images left out, oldest first; only then are the
//! oldest turns dropped.
//! Between trim points nothing already sent changes.
//!
//! Trim points are not stored. `plan` replays the whole chat, deciding at each user message
//! from what was there at the time, so the app, the CLI and scheduled runs agree, and a
//! retried turn keeps the decisions before it. This holds only while the inputs of a past
//! decision stay the same: everything in a `MessageCost` must come from the chat up to that
//! message, so the state and the tool definitions a message was sent with are stored with it
//! (`run_state::SentState`). What isn't (the model's window, the system prompt) moves trim
//! points when it changes, but those changes lose the provider's cache anyway.
//!
//! Decisions are made only where a turn starts. A run's own tool steps are appended without
//! a check, so a long run can still outgrow the window.

/// What one stored message costs, in full and in its reduced forms (estimated tokens).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MessageCost {
    /// A user message: a request was made here, and turns are dropped from one to the next.
    pub starts_turn: bool,
    /// The system prompt and tool definitions sent with that request. Read only where
    /// `starts_turn`.
    pub overhead: u64,
    /// In full, with `update`.
    pub tokens: u64,
    /// What saying how the chat's state changed takes of `tokens` (`run_state`).
    pub update: u64,
    /// What the first message sent takes instead, to say all of it.
    pub full_state: u64,
    /// Saved by shortening its long tool results.
    pub result_savings: u64,
    /// Saved by shortening its long text attachments. With `image_savings` it can be a token
    /// off: both change the same text, and each is rounded on its own.
    pub attachment_savings: u64,
    /// Saved by leaving its images out.
    pub image_savings: u64,
    pub images: u64,
    pub image_bytes: u64,
}

/// What one request may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Overhead plus history.
    pub tokens: u64,
    pub images: u64,
    pub image_bytes: u64,
}

/// The form each message is sent in, as positions in the history. They only ever move
/// forward as the chat grows, so nothing left out comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Messages before this one are dropped.
    pub first_kept: usize,
    /// Messages before this one have their long tool results shortened.
    pub short_results_before: usize,
    /// Messages before this one have their long text attachments shortened.
    pub short_attachments_before: usize,
    /// Messages before this one have their images left out.
    pub no_images_before: usize,
    /// Estimated tokens of the history as planned, without the overhead.
    pub tokens: u64,
}

impl MessageCost {
    /// `tokens` for the first message sent, which carries the whole state.
    fn tokens_first(&self) -> u64 {
        self.tokens - self.update + self.full_state
    }
}

/// What a trim point trims down to.
fn low(limit: u64) -> u64 {
    limit / 3 * 2 + limit % 3 * 2 / 3
}

/// Plans the request for the last user message of `costs`. Linear: every message is added,
/// reduced and dropped at most once.
pub fn plan(costs: &[MessageCost], limits: &Limits) -> Plan {
    // Providers expect a user message first, so nothing before one is ever sent.
    let first = costs
        .iter()
        .position(|c| c.starts_turn)
        .unwrap_or(costs.len());
    let mut p = Planner {
        costs,
        plan: Plan {
            first_kept: first,
            short_results_before: first,
            short_attachments_before: first,
            no_images_before: first,
            tokens: 0,
        },
        recoverable_results: 0,
        images: 0,
        image_bytes: 0,
    };
    for (i, c) in costs.iter().enumerate().skip(first) {
        p.plan.tokens += if i == first {
            c.tokens_first()
        } else {
            c.tokens
        };
        p.recoverable_results += c.result_savings;
        p.images += c.images;
        p.image_bytes += c.image_bytes;
        if c.starts_turn {
            p.trim(i, limits);
        }
    }
    p.plan
}

struct Planner<'a> {
    costs: &'a [MessageCost],
    plan: Plan,
    /// What shortening the tool results still sent in full would save.
    recoverable_results: u64,
    images: u64,
    image_bytes: u64,
}

impl Planner<'_> {
    /// Brings the request made at message `now` within `limits`, touching only messages
    /// before it: what the user just sent always goes out in full.
    fn trim(&mut self, now: usize, limits: &Limits) {
        let current = self.costs[now];
        // Each target is a share of the room the current message leaves, so one with large
        // attachments doesn't push out more of the chat than it needs to.
        let target = |limit: u64, current: u64| current + low(limit.saturating_sub(current));

        if self.images > limits.images || self.image_bytes > limits.image_bytes {
            let images = target(limits.images, current.images);
            let bytes = target(limits.image_bytes, current.image_bytes);
            while (self.images > images || self.image_bytes > bytes)
                && self.plan.no_images_before < now
            {
                self.leave_out_images();
            }
        }

        let room = limits.tokens.saturating_sub(current.overhead);
        // A run adds its own results on top of where it starts, and nothing is trimmed until
        // it ends, so results are shortened early once that would free over half the room.
        // This is no cap on what results take: only dropping turns could enforce one, and
        // the conversation is worth more than that while everything fits. So are the files
        // the user attached, which aren't shortened early.
        let results = room / 2;
        if self.recoverable_results > results {
            while self.recoverable_results > low(results) && self.plan.short_results_before < now {
                self.shorten_results();
            }
        }

        if self.plan.tokens > room {
            let tokens = target(room, current.tokens);
            while self.plan.tokens > tokens {
                let (results, attachments, images) = (
                    self.plan.short_results_before,
                    self.plan.short_attachments_before,
                    self.plan.no_images_before,
                );
                // The oldest message first. Of one message, the images go last: nothing is
                // left of them.
                let oldest = results.min(attachments).min(images);
                if oldest == now {
                    break;
                }
                if results == oldest {
                    self.shorten_results();
                } else if attachments == oldest {
                    self.shorten_attachments();
                } else {
                    self.leave_out_images();
                }
            }
            while self.plan.tokens > tokens && self.plan.first_kept < now {
                self.drop_turn();
            }
        }
    }

    fn leave_out_images(&mut self) {
        let c = &self.costs[self.plan.no_images_before];
        self.plan.tokens -= c.image_savings;
        self.images -= c.images;
        self.image_bytes -= c.image_bytes;
        self.plan.no_images_before += 1;
    }

    fn shorten_results(&mut self) {
        let c = &self.costs[self.plan.short_results_before];
        self.plan.tokens -= c.result_savings;
        self.recoverable_results -= c.result_savings;
        self.plan.short_results_before += 1;
    }

    fn shorten_attachments(&mut self) {
        self.plan.tokens -= self.costs[self.plan.short_attachments_before].attachment_savings;
        self.plan.short_attachments_before += 1;
    }

    /// Drops the oldest turn, which passes the state on to the next one. By then everything
    /// before the current message is reduced.
    fn drop_turn(&mut self) {
        let costs = self.costs;
        let mut tokens = costs[self.plan.first_kept].tokens_first();
        loop {
            let c = &costs[self.plan.first_kept];
            self.plan.tokens -= tokens - c.result_savings - c.attachment_savings - c.image_savings;
            self.plan.first_kept += 1;
            let next = &costs[self.plan.first_kept];
            tokens = next.tokens;
            if next.starts_turn {
                // Added first: `next` may be reduced already, to less than its update costs.
                self.plan.tokens += next.full_state;
                self.plan.tokens -= next.update;
                break;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small deterministic generator, so a failure names a seed that reproduces it.
    pub struct Rng(pub u64);

    impl Rng {
        /// Uniform enough in `0..n`.
        pub fn below(&mut self, n: u64) -> u64 {
            // SplitMix64.
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % n
        }

        pub fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
    }

    const NO_IMAGES: Limits = Limits {
        tokens: 1_000,
        images: 100,
        image_bytes: 1_000,
    };

    fn user(tokens: u64) -> MessageCost {
        MessageCost {
            starts_turn: true,
            tokens,
            ..Default::default()
        }
    }

    fn reply(tokens: u64) -> MessageCost {
        MessageCost {
            tokens,
            ..Default::default()
        }
    }

    /// A reply that costs `tokens`, all but `short` of it in long tool results.
    fn tool_reply(tokens: u64, short: u64) -> MessageCost {
        MessageCost {
            tokens,
            result_savings: tokens - short,
            ..Default::default()
        }
    }

    fn with_images(tokens: u64, images: u64) -> MessageCost {
        MessageCost {
            starts_turn: true,
            tokens,
            image_savings: tokens - 1,
            images,
            image_bytes: images,
            ..Default::default()
        }
    }

    /// A message that costs `tokens`, all but `short` of it in long text attachments.
    fn with_file(tokens: u64, short: u64) -> MessageCost {
        MessageCost {
            attachment_savings: tokens - short,
            ..user(tokens)
        }
    }

    /// What `plan` sends of `costs`, added up from scratch: tokens, tokens that shortening
    /// results would still save, images, image bytes.
    fn sent(costs: &[MessageCost], plan: &Plan) -> [u64; 4] {
        let mut out = [0; 4];
        for (i, c) in costs.iter().enumerate().skip(plan.first_kept) {
            out[0] += c.tokens;
            if i == plan.first_kept {
                out[0] = c.tokens - c.update + c.full_state;
            }
            if i < plan.short_results_before {
                out[0] -= c.result_savings;
            } else {
                out[1] += c.result_savings;
            }
            if i < plan.short_attachments_before {
                out[0] -= c.attachment_savings;
            }
            if i < plan.no_images_before {
                out[0] -= c.image_savings;
            } else {
                out[2] += c.images;
                out[3] += c.image_bytes;
            }
        }
        out
    }

    /// First kept, short results before, short attachments before, no images before.
    fn positions(p: &Plan) -> [usize; 4] {
        [
            p.first_kept,
            p.short_results_before,
            p.short_attachments_before,
            p.no_images_before,
        ]
    }

    #[test]
    fn low_is_two_thirds_without_overflow() {
        assert_eq!([0, 1, 2, 3, 100].map(low), [0, 0, 1, 2, 66]);
        assert_eq!(low(u64::MAX), u64::MAX / 3 * 2);
    }

    #[test]
    fn a_chat_exactly_at_the_limit_is_not_trimmed() {
        let mut costs = vec![user(400), reply(400), user(200)];
        assert_eq!(positions(&plan(&costs, &NO_IMAGES)), [0; 4]);
        costs[2].tokens += 1;
        assert_eq!(plan(&costs, &NO_IMAGES).first_kept, 2);
    }

    /// Whatever the chat holds, a plan changes only when a limit is passed, only forward,
    /// and then fits (or nothing older is left to give up).
    #[test]
    fn plans_change_only_at_trim_points_and_only_forward() {
        for seed in 0..400 {
            let mut rng = Rng(seed);
            let limits = Limits {
                tokens: 2_000 + rng.below(20_000),
                images: 1 + rng.below(30),
                image_bytes: 1_000 + rng.below(5_000),
            };
            let mut costs: Vec<MessageCost> = Vec::new();
            let mut last: Option<Plan> = None;
            for _ in 0..120 {
                let mut c = user(1 + rng.below(400));
                c.overhead = rng.below(1_500);
                if rng.chance(30) {
                    c.images = 1 + rng.below(limits.images);
                    c.image_bytes = 1 + rng.below(limits.image_bytes);
                    c.image_savings = c.images * 100;
                    c.tokens += c.image_savings;
                }
                if rng.chance(30) {
                    c.attachment_savings = rng.below(3_000);
                    c.tokens += c.attachment_savings;
                }
                c.full_state = rng.below(300);
                if rng.chance(30) {
                    c.update = rng.below(200);
                    c.tokens += c.update;
                }
                costs.push(c);
                let now = costs.len() - 1;
                let next = plan(&costs, &limits);
                let room = limits.tokens.saturating_sub(c.overhead);
                let over = |s: [u64; 4]| {
                    s[0] > room
                        || s[1] > room / 2
                        || s[2] > limits.images
                        || s[3] > limits.image_bytes
                };

                assert_eq!(sent(&costs, &next)[0], next.tokens, "seed {seed}");
                assert!(costs[next.first_kept].starts_turn, "seed {seed}");
                assert!(
                    !over(sent(&costs, &next)) || next.first_kept == now,
                    "seed {seed}: {next:?}"
                );
                if let Some(last) = last {
                    let (a, b) = (positions(&last), positions(&next));
                    assert!(a.iter().zip(b).all(|(a, b)| *a <= b), "seed {seed}");
                    assert_eq!(
                        a != b,
                        over(sent(&costs, &last)),
                        "seed {seed}: {a:?} {b:?}"
                    );
                }
                last = Some(next);

                // Up to two stored replies: a failed one can be followed by another.
                for _ in 0..rng.below(3) {
                    let short = 1 + rng.below(300);
                    let long = if rng.chance(50) { rng.below(4_000) } else { 0 };
                    costs.push(tool_reply(short + long, short));
                }
            }
        }
    }

    #[test]
    fn trim_points_are_far_apart() {
        let mut costs = Vec::new();
        let (mut trims, mut last) = (0, None);
        for _ in 0..200 {
            costs.push(user(10));
            let now = plan(&costs, &NO_IMAGES).first_kept;
            trims += u32::from(last.is_some_and(|l| l != now));
            last = Some(now);
            costs.push(reply(20));
        }
        // 30 tokens a turn against the third of 1,000 that a trim frees.
        assert!((10..=20).contains(&trims), "{trims}");
    }

    #[test]
    fn results_and_images_go_before_any_turn_is_dropped() {
        let mut costs = vec![
            user(50),
            tool_reply(200, 20),
            with_images(200, 2),
            tool_reply(200, 20),
            user(400),
        ];
        // 1,050 tokens, to be trimmed to 800: the oldest result and then the images are
        // enough, so the newer result stays.
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!(positions(&p), [0, 3, 3, 3]);
        assert_eq!(p.tokens, 1_050 - 180 - 199);
        // Turns go only once nothing before the current message is left to reduce.
        costs.extend([reply(500), user(100)]);
        assert_eq!(positions(&plan(&costs, &NO_IMAGES)), [6; 4]);
    }

    #[test]
    fn long_attachments_are_shortened_before_any_turn_is_dropped() {
        // 1,010 tokens, to be trimmed to 670: shortening the older file is enough.
        let mut costs = vec![with_file(450, 50), reply(50), with_file(450, 50), reply(50)];
        costs.push(user(10));
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!(positions(&p), [0, 1, 1, 0]);
        assert_eq!(p.tokens, 610);
        // It stays short, and the newer one is next.
        costs.extend([reply(440), user(10)]);
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!((p.first_kept, p.short_attachments_before), (0, 3));
        assert_eq!(p.tokens, 660);
    }

    #[test]
    fn of_one_message_files_are_shortened_before_images_are_left_out() {
        let mut both = with_images(400, 2);
        both.image_savings = 100;
        both.attachment_savings = 250;
        let costs = [both, reply(560), user(100)];
        assert_eq!(
            positions(&plan(&costs, &NO_IMAGES)),
            [2; 4],
            "both aren't enough"
        );
        let costs = [both, reply(300), user(310)];
        // 1,010 tokens, to be trimmed to 770.
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!((positions(&p), p.tokens), ([0, 1, 1, 0], 760));
    }

    /// Shortening text makes no room for images, so their own limits leave files alone.
    #[test]
    fn image_limits_do_not_shorten_files() {
        let limits = Limits {
            images: 10,
            image_bytes: 1_000,
            tokens: 1_000_000,
        };
        let mut both = with_images(5_000, 4);
        both.image_savings = 100;
        both.attachment_savings = 4_000;
        let costs = [both, reply(1), both, reply(1), both];
        let p = plan(&costs, &limits);
        assert_eq!((positions(&p), p.tokens), ([0, 0, 0, 1], 15_002 - 100));
    }

    /// The early limit is for what runs add, not for files the user attached.
    #[test]
    fn attachments_stay_in_full_while_everything_fits() {
        let costs = [with_file(900, 10), reply(50), user(50)];
        assert_eq!(positions(&plan(&costs, &NO_IMAGES)), [0; 4]);
    }

    #[test]
    fn the_file_just_sent_goes_out_in_full() {
        let costs = [with_file(300, 10), reply(10), with_file(5_000, 10)];
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!((positions(&p), p.tokens), ([2; 4], 5_000));
    }

    /// The reply to a message can't affect how that message was sent.
    #[test]
    fn a_reply_does_not_change_the_decision_before_it() {
        let asked = [user(400), reply(400), user(150)];
        let before = plan(&asked, &NO_IMAGES);
        let mut answered = asked.to_vec();
        answered.push(tool_reply(5_000, 10));
        let after = plan(&answered, &NO_IMAGES);
        assert_eq!(positions(&before), positions(&after));
    }

    /// Definitions loaded later in the chat are charged only from then on (#155). Charging
    /// today's to every past decision would invent a trim point that never happened.
    #[test]
    fn a_later_rise_in_overhead_leaves_earlier_decisions_alone() {
        let with = |overhead: u64, tokens: u64| MessageCost {
            overhead,
            ..user(tokens)
        };
        let costs = [
            with(20, 300),
            reply(300),
            with(20, 300),
            reply(20),
            with(60, 10),
        ];
        assert_eq!(positions(&plan(&costs, &NO_IMAGES)), [0; 4]);
        let snapshot: Vec<_> = costs
            .iter()
            .map(|c| MessageCost {
                overhead: 120,
                ..*c
            })
            .collect();
        assert_ne!(positions(&plan(&snapshot, &NO_IMAGES)), [0; 4]);
    }

    /// The first message sent says the whole state, so what it costs depends on which one
    /// that is.
    #[test]
    fn dropping_a_turn_moves_the_full_state_to_the_next() {
        let with = |tokens: u64, update: u64, full_state: u64| MessageCost {
            update,
            full_state,
            ..user(tokens + update)
        };
        let costs = [with(100, 0, 50), reply(100), with(100, 20, 60)];
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!((p.first_kept, p.tokens), (0, 150 + 100 + 120));
        let limits = Limits {
            tokens: 369,
            ..NO_IMAGES
        };
        let p = plan(&costs, &limits);
        assert_eq!((p.first_kept, p.tokens), (2, 160));
        // One token more and nothing is dropped.
        let limits = Limits {
            tokens: 370,
            ..NO_IMAGES
        };
        assert_eq!(plan(&costs, &limits).first_kept, 0);
    }

    #[test]
    fn a_retried_turn_keeps_the_decisions_before_it() {
        let mut costs: Vec<_> = (0..40).flat_map(|_| [user(30), reply(40)]).collect();
        costs.push(user(30));
        let kept = plan(&costs, &NO_IMAGES);
        costs.extend([reply(900), user(5)]);
        assert_ne!(positions(&plan(&costs, &NO_IMAGES)), positions(&kept));
        costs.truncate(81);
        assert_eq!(plan(&costs, &NO_IMAGES), kept);
    }

    #[test]
    fn results_are_shortened_early_once_that_frees_over_half_the_room() {
        let costs = [
            user(10),
            tool_reply(300, 10),
            user(10),
            tool_reply(300, 10),
            user(10),
        ];
        // 630 of 1,000 tokens: it fits, but a run needs room for its own results.
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!(positions(&p), [0, 2, 0, 0]);
    }

    /// The early limit is on what shortening would free, not on what results take.
    #[test]
    fn results_that_shortening_would_not_help_stay_while_they_fit() {
        // Results take 600 of 1,000 tokens, but shortening them frees only 400.
        let long = [user(10), tool_reply(600, 200), user(10)];
        assert_eq!(positions(&plan(&long, &NO_IMAGES)), [0; 4]);
        // Many short results: nothing to free, and no turn is dropped for them.
        let mut short: Vec<_> = (0..12)
            .flat_map(|_| [user(10), tool_reply(60, 60)])
            .collect();
        short.push(user(10));
        assert_eq!(positions(&plan(&short, &NO_IMAGES)), [0; 4]);
    }

    #[test]
    fn images_have_their_own_limits() {
        let limits = Limits {
            images: 10,
            image_bytes: 1_000,
            tokens: 1_000_000,
        };
        let mut costs = vec![with_images(50, 4), reply(1), with_images(50, 4), reply(1)];
        costs.push(with_images(50, 4));
        // 12 images. The current 4 leave room for 6, trimmed to 4.
        assert_eq!(positions(&plan(&costs, &limits)), [0, 0, 0, 1]);
        costs[0].image_bytes = 990;
        costs[0].images = 1;
        costs[4].image_bytes = 7;
        assert_eq!(positions(&plan(&costs, &limits)), [0, 0, 0, 1], "bytes");
        // Images left out stay out, though there is room for them again.
        costs.extend([reply(1), user(1)]);
        assert_eq!(plan(&costs, &limits).no_images_before, 1);
    }

    #[test]
    fn the_current_message_is_kept_whatever_it_costs() {
        for overhead in [0, 1_000, u64::from(u32::MAX) * 2] {
            let big = MessageCost {
                overhead,
                ..with_images(50_000, 80)
            };
            assert_eq!(positions(&plan(&[big], &NO_IMAGES)), [0; 4]);
            let p = plan(&[user(10), tool_reply(500, 5), big], &NO_IMAGES);
            assert_eq!(positions(&p), [2; 4]);
            assert_eq!(p.tokens, 50_000);
        }
    }

    /// A long message leaves what fits beside it, not nothing.
    #[test]
    fn a_large_current_message_does_not_clear_the_chat() {
        let mut costs: Vec<_> = (0..10).flat_map(|_| [user(20), reply(20)]).collect();
        costs.push(user(700));
        let p = plan(&costs, &NO_IMAGES);
        assert_eq!(p.first_kept, 10, "200 of the 300 left");
        assert_eq!(p.tokens, 900);
    }

    #[test]
    fn a_history_without_a_user_message_sends_nothing() {
        assert_eq!(plan(&[], &NO_IMAGES).first_kept, 0);
        assert_eq!(plan(&[reply(5), reply(5)], &NO_IMAGES).first_kept, 2);
        assert_eq!(plan(&[reply(5), user(5)], &NO_IMAGES).first_kept, 1);
    }

    /// Would take hours if a trim rescanned the kept history.
    #[test]
    fn planning_is_linear() {
        let costs: Vec<_> = (0..500_000)
            .flat_map(|_| [user(1), tool_reply(2, 1)])
            .chain([user(1)])
            .collect();
        let limits = Limits {
            tokens: 900_000,
            ..NO_IMAGES
        };
        let p = plan(&costs, &limits);
        assert!(p.first_kept > 0 && p.tokens <= limits.tokens);
    }
}
