// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use equix::{EquiX, Solution, SolutionByteArray};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Proof {
    pub(crate) nonce: u64,
    pub(crate) solution: SolutionByteArray,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Puzzle {
    // Comes from the TLS connection, so proofs cannot be prepared or used elsewhere.
    pub challenge: [u8; 32],
    pub number: u64,
    pub effort: u32,
}

impl Puzzle {
    pub fn solve(&self) -> Proof {
        if self.effort == 0 {
            return Proof::default();
        }
        (0..)
            .filter_map(|nonce| Some((nonce, EquiX::new(&self.seed(nonce)).ok()?)))
            .flat_map(|(nonce, equix)| {
                equix.solve().into_iter().map(move |solution| Proof {
                    nonce,
                    solution: solution.to_bytes(),
                })
            })
            .find(|proof| self.is_worth(proof))
            .expect("there are more nonces than anybody can try")
    }

    pub fn accepts(&self, proof: &Proof) -> bool {
        // Only contacts know the addresses of phones, so those ask for no work.
        if self.effort == 0 {
            return true;
        }
        self.is_worth(proof)
            && Solution::try_from_bytes(&proof.solution).is_ok_and(|solution| {
                equix::verify(&self.seed(proof.nonce), &solution).is_ok()
            })
    }

    fn is_worth(&self, proof: &Proof) -> bool {
        let digest: [u8; 32] = Sha256::new()
            .chain_update(self.seed(proof.nonce))
            .chain_update(proof.solution)
            .finalize()
            .into();
        let [first, second, third, fourth, ..] = digest;
        let luck = u32::from_be_bytes([first, second, third, fourth]);
        luck.checked_mul(self.effort).is_some()
    }

    fn seed(&self, nonce: u64) -> Vec<u8> {
        [
            self.challenge.as_slice(),
            &self.number.to_be_bytes(),
            &nonce.to_be_bytes(),
        ]
        .concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUZZLE: Puzzle = Puzzle {
        challenge: [7; 32],
        number: 3,
        effort: 4,
    };

    #[test]
    fn proofs_fit_only_their_own_puzzle() {
        let proof = PUZZLE.solve();
        assert!(PUZZLE.accepts(&proof));

        let other_number = Puzzle {
            number: 4,
            ..PUZZLE
        };
        let other_challenge = Puzzle {
            challenge: [8; 32],
            ..PUZZLE
        };
        let too_hard = Puzzle {
            effort: u32::MAX,
            ..PUZZLE
        };
        for other in [other_number, other_challenge, too_hard] {
            assert!(!other.accepts(&proof));
        }
        assert!(!PUZZLE.accepts(&Proof::default()));

        let free = Puzzle {
            effort: 0,
            ..PUZZLE
        };
        assert!(free.accepts(&free.solve()));
    }
}
