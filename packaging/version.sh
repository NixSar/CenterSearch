#!/bin/bash
# The version of CenterSearch, from Cargo.toml.
grep -m 1 '^version = ' Cargo.toml | cut -d '"' -f 2
