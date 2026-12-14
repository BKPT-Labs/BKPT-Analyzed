// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
impl BuildView {
    pub(super) fn check_generated_outputs(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || self.generated_check.is_some()
            || self.generated_inputs.is_empty()
            || self.outcomes.is_none()
        {
            return;
        }
        let generation = self.generation;
        self.generated_check = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((revision, hashes)) = this.read_with(cx, |this, _| {
                    (
                        this.generated_revision,
                        this.outcomes
                            .iter()
                            .flat_map(|outcome| outcome.units.values())
                            .flat_map(|unit| unit.hook_outputs.values())
                            .map(|artifact| (artifact.path.clone(), artifact.fingerprint.clone()))
                            .collect::<BTreeMap<_, _>>(),
                    )
                }) else {
                    return;
                };
                let valid = cx
                    .background_spawn(async move {
                        hashes.iter().all(|(path, hash)| {
                            bkpt_build::cmake_driver::file_fingerprint(path)
                                .is_ok_and(|actual| actual == *hash)
                        })
                    })
                    .await;
                let Ok(repeat) = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    if this.generated_revision != revision {
                        return true;
                    }
                    this.generated_check = None;
                    if !valid {
                        this.outputs_stale = true;
                        this.source_changed.store(true, Ordering::Release);
                        this.invalidate_firmware(cx);
                        cx.notify();
                    }
                    false
                }) else {
                    return;
                };
                if !repeat {
                    return;
                }
            }
        }));
    }
}
