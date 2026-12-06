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
p $V '        self.set_ceiling(Some(self.file_end()));' '        self.set_ceiling(None); // planted' $K
p $C '                if let Err(ended @ (Error::Poisoned | Error::Expired)) = self.give_back_if(wait, GIVES_BACK) {
                    return Err(ended);
                }
                return Ok(None);' '                return Ok(None); // planted' $K
