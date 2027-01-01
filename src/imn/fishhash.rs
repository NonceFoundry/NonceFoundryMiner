// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// This file is a port of the FishHash proof-of-work algorithm from the
// `fish_hash` crate (version 0.3.0) by Iron Fish, https://github.com/iron-fish/ironfish,
// which is licensed under the MPL-2.0. Changes from the original: the cache and dataset
// sizes are parameters instead of constants, hashing takes `&self` so it can run on many
// threads, and the dataset is built up front in parallel instead of lazily.
// With the original sizes and seed it produces the same hashes as the original.
//
// This copy keeps only the light cache and dataset items, and builds the dataset in parts
// so that it never has to fit in memory.

use rayon::prelude::*;
use sha3::{Digest, Keccak512};

const FNV_PRIME: u32 = 0x0100_0193;
const FULL_DATASET_ITEM_PARENTS: u32 = 512;
const LIGHT_CACHE_ROUNDS: usize = 3;

pub type Hash512 = [u32; 16];
pub type Hash1024 = [u32; 32];

fn keccak512(words: &Hash512) -> Hash512 {
    let mut bytes = [0u8; 64];
    for (i, word) in words.iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    words_from_bytes(&Keccak512::digest(bytes))
}

fn words_from_bytes(bytes: &[u8]) -> Hash512 {
    let mut words = [0u32; 16];
    for (i, word) in words.iter_mut().enumerate() {
        *word = u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    }
    words
}

fn fnv1(u: u32, v: u32) -> u32 {
    u.wrapping_mul(FNV_PRIME) ^ v
}

fn fnv1_512(u: &Hash512, v: &Hash512) -> Hash512 {
    let mut r = [0u32; 16];
    for i in 0..16 {
        r[i] = fnv1(u[i], v[i]);
    }
    r
}

pub fn build_light_cache(seed: &[u8; 32], items: u32) -> Vec<Hash512> {
    let mut cache = Vec::with_capacity(items as usize);
    let mut item = words_from_bytes(&Keccak512::digest(seed));
    cache.push(item);
    for _ in 1..items {
        item = keccak512(&item);
        cache.push(item);
    }

    for _ in 0..LIGHT_CACHE_ROUNDS {
        for i in 0..items {
            // First index: the item's first word
            let v = cache[i as usize][0] % items;
            // Second index: the previous item, wrapping around
            let w = items.wrapping_add(i.wrapping_sub(1)) % items;

            let mut x = [0u32; 16];
            for j in 0..16 {
                x[j] = cache[v as usize][j] ^ cache[w as usize][j];
            }
            cache[i as usize] = keccak512(&x);
        }
    }
    cache
}

fn calculate_dataset_item_1024(light_cache: &[Hash512], index: usize) -> Hash1024 {
    let cache_items = light_cache.len() as u32;
    let seed0 = (index * 2) as u32;
    let seed1 = seed0 + 1;

    let mut mix0 = light_cache[(seed0 % cache_items) as usize];
    let mut mix1 = light_cache[(seed1 % cache_items) as usize];
    mix0[0] ^= seed0;
    mix1[0] ^= seed1;

    mix0 = keccak512(&mix0);
    mix1 = keccak512(&mix1);

    for j in 0..FULL_DATASET_ITEM_PARENTS {
        let t0 = fnv1(seed0 ^ j, mix0[(j % 16) as usize]);
        let t1 = fnv1(seed1 ^ j, mix1[(j % 16) as usize]);
        mix0 = fnv1_512(&mix0, &light_cache[(t0 % cache_items) as usize]);
        mix1 = fnv1_512(&mix1, &light_cache[(t1 % cache_items) as usize]);
    }

    mix0 = keccak512(&mix0);
    mix1 = keccak512(&mix1);

    let mut item = [0u32; 32];
    item[..16].copy_from_slice(&mix0);
    item[16..].copy_from_slice(&mix1);
    item
}

/// Computes consecutive dataset items on all CPU threads, starting at `first`.
pub fn fill(light_cache: &[Hash512], first: usize, items: &mut [Hash1024]) {
    items.par_iter_mut().enumerate()
        .for_each(|(i, item)| *item = calculate_dataset_item_1024(light_cache, first + i));
}

#[cfg(test)]
mod tests {
    use super::*;
    use imoney_core::Hash;
    use imoney_pow::{network_seed, HallmarkPow, PowMode, PowParams};

    #[test]
    fn parts_match_the_network_dataset() {
        let params = PowParams::dev();
        let genesis = Hash::from_bytes([9; 32]);
        let full = HallmarkPow::new(params, genesis, PowMode::Full);
        let context = full.context();
        let expected = context.dataset_words().unwrap();
        let cache = build_light_cache(&network_seed(&genesis), params.light_cache_items);
        let mut part = vec![[0; 32]; 1000];
        for first in [0, 777, expected.len() - 1000] {
            fill(&cache, first, &mut part);
            assert_eq!(part, expected[first..first + 1000]);
        }
    }
}
