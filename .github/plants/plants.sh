#!/usr/bin/env bash
# Each plant is a fault put by hand into a file #194 changes; every one must be caught. Run i of N runs the plants
# whose number is i modulo N.
set -u
SHARD=$1; N=$2; i=0
V=crates/kernel/src/tree/vacuum.rs; T=crates/kernel/src/tree.rs; C=crates/kernel/src/commit.rs
K=(-p hardwood-kernel -p hardwood-checks --test vacuum --test plants --test vacuumed)
p() {
  if (( i++ % N == SHARD )); then python3 .github/plants/plant.py "$@"; fi
}
p $V '        if self.moves == 0 {
            return false;' '        if self.moves == u64::MAX {
            return false;' "${K[@]}"
p $V '        if !self.dropped.is_empty() && self.put_off == 0 {' '        if false {' "${K[@]}"
p $V '        if !self.dropped.is_empty() && self.put_off == 0 {' '        if !self.dropped.is_empty() {' "${K[@]}"
p $V '        if self.tail_steps >= TAIL_STEPS {' '        if self.tail_steps >= TAIL_STEPS + 100 {' "${K[@]}"
p $V '        if self.tail_steps >= TAIL_STEPS {' '        if self.tail_steps >= TAIL_STEPS - 1 {' "${K[@]}"
p $V '.chain(oldest).min()' '.chain(None).min()' "${K[@]}"
p $V '        freed.give(said.unwrap_or_default());' '        let _planted = said;' "${K[@]}"
p $V '.map(|(_, extent)| extent).chain(said);' '.map(|(_, extent)| extent).chain(None);' "${K[@]}"
p $V '.any(|(first, _)| first >= tail)' '.any(|(first, _)| first > tail)' "${K[@]}"
p $V '.any(|(first, _)| first >= tail)' '.any(|(_planted, _)| true)' "${K[@]}"
p $V '            && (ends.saturating_sub(tail) >= least || self.ceiling().is_some())' '            && (ends.saturating_sub(tail) >= least)' "${K[@]}"
p $V '            && (ends.saturating_sub(tail) >= least || self.ceiling().is_some())' '            && (self.ceiling().is_some())' "${K[@]}"
p $V '            && (ends.saturating_sub(tail) >= least || self.ceiling().is_some())' '            && (ends.saturating_sub(tail) >= 0 || self.ceiling().is_some())' "${K[@]}"
p $V '        let (end, ends) = (self.store.end(), self.file_end());' '        let (end, ends) = (self.store.end(), self.store.end());' "${K[@]}"
p $V '        let (end, ends) = (self.store.end(), self.file_end());' '        let (end, ends) = (self.file_end(), self.file_end());' "${K[@]}"
p $V '            Some((first, pages)) if first + pages == end => first,' '            Some((first, _planted)) => first,' "${K[@]}"
p $V '        if self.dropped.is_empty() {
            self.tail_steps' '        if true {
            self.tail_steps' "${K[@]}"
p $V '        if self.dropped.is_empty() {
            self.tail_steps' '        if !self.dropped.is_empty() {
            self.tail_steps' "${K[@]}"
p $V '        self.set_ceiling(Some(self.file_end()));' '        self.set_ceiling(None); // planted' "${K[@]}"
p $V '        self.set_ceiling(Some(self.file_end()));' '        self.set_ceiling(Some(self.store.end()));' "${K[@]}"
p $V '            write.frees_tail = true;' '            write.frees_tail = false;' "${K[@]}"
p $V '        self.store.end().min(self.store.room())
    }' '        self.store.end()
    }' "${K[@]}"
p $V '        let cut = self.file_end().saturating_sub(ceiling) >= moves;' '        let cut = self.store.end().saturating_sub(ceiling) >= moves;' "${K[@]}"
p $T '            Ok(_) if !write.frees_tail => self.tail_steps = 0,' '            Ok(_) if false => self.tail_steps = 0,' "${K[@]}"
p $T 'self.write_space(write.frees_tail)' 'self.write_space(false)' "${K[@]}"
p $T 'if lowest { self.space.take_lowest(pages) }' 'if lowest { self.space.take(pages) }' "${K[@]}"
p $C '            Some(None) if wait && self.free_the_tail()? => {' '            Some(None) if false => {' "${K[@]}"
p $C '            Some(None) if wait && self.free_the_tail()? => {' '            Some(None) if self.free_the_tail()? => {' "${K[@]}"
p $C '                if let Err(ended @ (Error::Poisoned | Error::Expired)) = self.give_back_if(wait, GIVES_BACK) {
                    return Err(ended);
                }
                return Ok(None);' '                return Ok(None); // planted' "${K[@]}"
p $C '        if self.refuses_cuts || !self.tree.tail(oldest, GIVES_BACK) {' '        if !self.tree.tail(oldest, GIVES_BACK) {' "${K[@]}"
p $C '        let oldest = self.oldest_reader;
        if self.refuses_cuts' '        let oldest = None;
        if self.refuses_cuts' "${K[@]}"
