//! 項目 1 つをどうするかを決める（§5.3 の表）。決めた操作は [`crate::planner`] の木に当てながら積む。
//!
//! **決めてから出す。** 要るもの（親が片付いていること、置き先が空いていること）がそろうまで操作を 1 つも出さずに待つ。
//! 途中まで出して待つと、その先が保留になったときに、半端な状態が残るため。

use crate::input::{Access, Digest, DriveContent, ItemKind, Mode, PcContent};
use crate::names::is_kept_on_pc;
use crate::plan::{HoldReason, StepReason};
use crate::planner::{Planner, Side, Wait};
use crate::world::{DriveAt, OnDrive, OnPc, State};

/// 今は決められない。
pub(crate) enum Stop {
    Wait(Wait),
    Hold(HoldReason),
}

/// 置き場所: 親の項目と、名前。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) parent: usize,
    pub(crate) name: Box<str>,
}

/// 両側にあるファイルの中身をどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Same,
    Send,
    Replace,
    /// PC の編集を別名で残してから、Drive の版に置き換える。
    KeepBoth(StepReason),
}

/// 両側で違う場所にあるとき、どちらを動かすか。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Move {
    None,
    OnDrive(Place),
    OnPc(Place, StepReason),
}

impl Planner<'_> {
    pub(crate) fn settle(&mut self, index: usize) -> Result<State, Stop> {
        let entity = &self.world.entities[index];
        match (entity.pc.clone(), entity.drive.clone()) {
            (Some(pc), OnDrive::At(at)) => self.settle_both(index, &pc, &at),
            (Some(pc), OnDrive::Never) => self.settle_new_on_pc(index, &pc),
            (Some(pc), OnDrive::Deleted) => self.settle_deleted_on_drive(index, &pc),
            (Some(pc), OnDrive::AccessLost) => self.settle_access_lost(index, &pc),
            (None, OnDrive::At(at)) => self.settle_missing_on_pc(index, &at),
            (None, _) => {
                self.parent_in_ledger_is_ready(index)?;
                Ok(State::Removing)
            }
            (Some(_), OnDrive::Unknown) => Err(Stop::Hold(HoldReason::DriveStateUnknown)),
        }
    }

    /// 両側にある（台帳に無ければ、同じ場所に両方で新しくできた）。
    fn settle_both(&mut self, index: usize, pc: &OnPc, at: &DriveAt) -> Result<State, Stop> {
        let content = self.compare_content(index, pc, at).map_err(Stop::Hold)?;
        let moving = self.compare_place(index, pc, at).map_err(Stop::Hold)?;
        let (goal, side) = match &moving {
            Move::OnDrive(place) => (place.clone(), Some(Side::Drive)),
            Move::OnPc(place, _) => (place.clone(), Some(Side::Pc)),
            Move::None => (self.place(Side::Pc, pc.node), None),
        };
        self.parent_is_ready(goal.parent)?;
        self.slot_is_free(Side::Ledger, &goal, index)?;
        let missing = match side {
            Some(side) => {
                let missing = self.missing_folders(side, goal.parent)?;
                let landing = missing
                    .first()
                    .map_or(goal.parent, |first| self.folder_above(side, *first));
                if missing.is_empty() {
                    self.slot_is_free(side, &goal, index)?;
                }
                if side == Side::Drive {
                    self.can_add_to(landing)?;
                }
                missing
            }
            None => Vec::new(),
        };

        match moving {
            Move::None => {}
            Move::OnDrive(place) => {
                self.create_folders(Side::Drive, &missing);
                self.move_on_drive(index, &place);
            }
            Move::OnPc(place, reason) => {
                self.create_folders(Side::Pc, &missing);
                self.refresh_file_id(index);
                self.move_on_pc(index, &place, reason);
            }
        }
        match content {
            Content::Same => self.record_if_stale(index),
            Content::Send => self.send_update(index),
            Content::Replace => self.replace_on_pc(index, None, StepReason::ChangedOnDrive),
            Content::KeepBoth(reason) => {
                let copy = self.keep_copy_on_pc(index, reason);
                self.replace_on_pc(index, copy, reason);
            }
        }
        Ok(State::Settled)
    }

    fn compare_content(
        &self,
        index: usize,
        pc: &OnPc,
        at: &DriveAt,
    ) -> Result<Content, HoldReason> {
        let (on_drive, co_editing) = match at.content {
            DriveContent::Folder => return Ok(Content::Same),
            DriveContent::Collaborative => return Err(HoldReason::UnsupportedKind),
            DriveContent::File { digest, co_editing } => (digest, co_editing),
        };
        let on_pc = readable(pc)?;
        if on_pc == on_drive {
            return Ok(Content::Same);
        }
        let last = self.world.entities[index]
            .record
            .as_ref()
            .and_then(|r| r.digest);
        if last != Some(on_drive) {
            // Drive が変わった。PC も変わったかで分かれる。
            return match (self.mode, last) {
                (Mode::OneWay, Some(_)) => Err(HoldReason::ChangedOnDriveFirst),
                (Mode::OneWay, None) => Err(HoldReason::DifferentFileOnDrive),
                (Mode::TwoWay, _) if last == Some(on_pc) => Ok(Content::Replace),
                // 閲覧だけのファイルへの編集は、Drive も変わっていても送らない。
                (Mode::TwoWay, _) if at.access == Access::ViewOnly => {
                    Ok(Content::KeepBoth(StepReason::ViewOnly))
                }
                (Mode::TwoWay, _) => Ok(Content::KeepBoth(StepReason::ChangedOnBoth)),
            };
        }
        // PC だけが変わった。
        match (at.access, co_editing, self.mode) {
            (Access::Edit, false, _) => Ok(Content::Send),
            (Access::ViewOnly, _, Mode::OneWay) => Err(HoldReason::ViewOnly),
            (Access::Edit, true, Mode::OneWay) => Err(HoldReason::CoEditing),
            (Access::ViewOnly, _, Mode::TwoWay) => Ok(Content::KeepBoth(StepReason::ViewOnly)),
            (Access::Edit, true, Mode::TwoWay) => Ok(Content::KeepBoth(StepReason::CoEditing)),
        }
    }

    fn compare_place(&self, index: usize, pc: &OnPc, at: &DriveAt) -> Result<Move, HoldReason> {
        let here = self.place(Side::Pc, pc.node);
        let there = self.place(Side::Drive, at.node);
        if here == there {
            return Ok(Move::None);
        }
        let moved_on_drive = self.recorded_place(index).is_none_or(|last| last != there);
        match (moved_on_drive, at.access, self.mode) {
            // 両側で違う名前にしたときも、Drive に合わせる。
            (true, _, Mode::TwoWay) => Ok(Move::OnPc(there, StepReason::RenamedOnDrive)),
            (true, _, Mode::OneWay) => Err(HoldReason::ChangedOnDriveFirst),
            (false, Access::Edit, _) => Ok(Move::OnDrive(here)),
            (false, Access::ViewOnly, Mode::TwoWay) => Ok(Move::OnPc(there, StepReason::ViewOnly)),
            (false, Access::ViewOnly, Mode::OneWay) => Err(HoldReason::ViewOnly),
        }
    }

    fn settle_new_on_pc(&mut self, index: usize, pc: &OnPc) -> Result<State, Stop> {
        let is_file = self.world.entities[index].kind == ItemKind::File;
        if is_file {
            readable(pc).map_err(Stop::Hold)?;
        }
        let goal = self.place(Side::Pc, pc.node);
        if is_file && is_kept_on_pc(&goal.name) {
            return Err(Stop::Hold(HoldReason::KeptOnPc));
        }
        self.parent_is_ready(goal.parent)?;
        let missing = self.missing_folders(Side::Drive, goal.parent)?;
        let landing = missing
            .first()
            .map_or(goal.parent, |first| self.folder_above(Side::Drive, *first));
        self.can_add_to(landing)?;
        if missing.is_empty() {
            self.slot_is_free(Side::Drive, &goal, index)?;
        }
        self.slot_is_free(Side::Ledger, &goal, index)?;

        self.create_folders(Side::Drive, &missing);
        if is_file {
            self.send_new(index);
        } else {
            self.create_drive_folder(index, StepReason::NewOnPc);
        }
        Ok(State::Settled)
    }

    fn settle_deleted_on_drive(&mut self, index: usize, pc: &OnPc) -> Result<State, Stop> {
        if self.mode == Mode::OneWay {
            return Err(Stop::Hold(HoldReason::ChangedOnDriveFirst));
        }
        self.parent_in_ledger_is_ready(index)?;
        // 名前だけの変更も、本人の変更とみなして消さない。
        if self.changed_on_pc(index, pc)? {
            return Err(Stop::Hold(HoldReason::ChangedOnPcButDeletedOnDrive));
        }
        Ok(State::Removing)
    }

    fn settle_access_lost(&mut self, index: usize, pc: &OnPc) -> Result<State, Stop> {
        let entity = &self.world.entities[index];
        if entity.kind == ItemKind::File {
            let last = entity.record.as_ref().and_then(|r| r.digest);
            // 送っていない編集が無いファイルは、最初に消してある（[`Planner::purge_lost_files`]）。
            if Some(readable(pc).map_err(Stop::Hold)?) != last {
                return Err(Stop::Hold(HoldReason::AccessLostWithUnsentEdit));
            }
        }
        Ok(State::Removing)
    }

    /// PC に無い。台帳に無ければ Drive で新しくできたもの、あれば PC で消されたもの。
    fn settle_missing_on_pc(&mut self, index: usize, at: &DriveAt) -> Result<State, Stop> {
        if at.content == DriveContent::Collaborative {
            return Err(Stop::Hold(HoldReason::UnsupportedKind));
        }
        let entity = &self.world.entities[index];
        let goal = self.place(Side::Drive, at.node);
        let reason = match &entity.record {
            // 一方向で PC に無く、台帳にあるものは、最初に保留にしてある。
            _ if self.mode == Mode::OneWay => return Err(Stop::Hold(HoldReason::OnlyOnDrive)),
            None => StepReason::NewOnDrive,
            Some(record) => {
                let changed = match at.content {
                    DriveContent::File { digest, co_editing } => {
                        co_editing || record.digest != Some(digest)
                    }
                    _ => false,
                };
                let moved = self.recorded_place(index).is_none_or(|last| last != goal);
                if !changed && !moved && !record.arriving && at.access == Access::Edit {
                    self.parent_is_ready(goal.parent)?;
                    return Ok(State::Removing);
                }
                StepReason::RestoredOnPc
            }
        };
        self.parent_is_ready(goal.parent)?;
        let missing = self.missing_folders(Side::Pc, goal.parent)?;
        if missing.is_empty() {
            self.slot_is_free(Side::Pc, &goal, index)?;
        }
        self.slot_is_free(Side::Ledger, &goal, index)?;

        self.create_folders(Side::Pc, &missing);
        if self.world.entities[index].kind == ItemKind::File {
            self.place_on_pc(index, reason);
        } else {
            self.create_pc_folder(index, reason);
        }
        Ok(State::Settled)
    }

    fn changed_on_pc(&self, index: usize, pc: &OnPc) -> Result<bool, Stop> {
        let entity = &self.world.entities[index];
        if entity.kind == ItemKind::File {
            let last = entity.record.as_ref().and_then(|r| r.digest);
            if Some(readable(pc).map_err(Stop::Hold)?) != last {
                return Ok(true);
            }
        }
        Ok(self
            .recorded_place(index)
            .is_none_or(|last| last != self.place(Side::Pc, pc.node)))
    }

    fn can_add_to(&self, folder: usize) -> Result<(), Stop> {
        match self.world.entities[folder].drive_at().map(|at| at.access) {
            Some(Access::Edit) => Ok(()),
            _ => Err(Stop::Hold(HoldReason::CannotAddToFolder)),
        }
    }

    fn parent_in_ledger_is_ready(&self, index: usize) -> Result<(), Stop> {
        match self.recorded_place(index) {
            Some(place) => self.parent_is_ready(place.parent),
            None => Ok(()),
        }
    }

    fn parent_is_ready(&self, parent: usize) -> Result<(), Stop> {
        match self.world.entities[parent].state {
            State::Settled | State::Removing => Ok(()),
            State::Pending => Err(Stop::Wait(Wait::Settled(parent))),
            State::Removed | State::Held(_) => Err(Stop::Hold(HoldReason::ParentHeld)),
        }
    }
}

/// 読めた内容。読めないものは、変わったかどうかも分からないので触らない。
pub(crate) fn readable(pc: &OnPc) -> Result<Digest, HoldReason> {
    match pc.content {
        PcContent::File(digest) => Ok(digest),
        PcContent::Changing => Err(HoldReason::Changing),
        PcContent::Unreadable => Err(HoldReason::Unreadable),
        PcContent::Folder | PcContent::Link => Err(HoldReason::KindChanged),
    }
}
