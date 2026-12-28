//! The commands. Each takes the arguments after its name and returns the exit
//! code: 0 for success, 1 for failure, 2 for wrong usage, unless the command
//! has a convention of its own such as `grep` and `diff`.

pub mod blocks;
pub mod cat;
pub mod copy;
pub mod date;
pub mod diff;
pub mod dump;
pub mod echo;
pub mod expr;
pub mod file;
pub mod files;
pub mod find;
pub mod grep;
pub mod gzip;
pub mod layout;
pub mod less;
pub mod ls;
pub mod misc;
pub mod paths;
pub mod perm;
pub mod run;
pub mod sed;
pub mod sort;
pub mod stat;
pub mod sum;
pub mod tail;
pub mod tar;
pub mod test;
pub mod tr;
pub mod tree;
pub mod tty;
pub mod usage;
pub mod wc;
pub mod xargs;
