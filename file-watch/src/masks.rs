//! The watch and event masks, with inotify's names and values.

macro_rules! mask {
    ($name:ident { $($flag:ident = $value:expr),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(u32);

        impl $name {
            $(pub const $flag: $name = $name($value);)*

            pub const fn bits(self) -> u32 {
                self.0
            }
            pub const fn from_bits(bits: u32) -> $name {
                $name(bits)
            }
            pub const fn contains(self, other: $name) -> bool {
                self.0 & other.0 == other.0
            }
            pub const fn intersects(self, other: $name) -> bool {
                self.0 & other.0 != 0
            }
        }

        impl std::ops::BitOr for $name {
            type Output = $name;
            fn bitor(self, other: $name) -> $name {
                $name(self.0 | other.0)
            }
        }

        impl std::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, other: $name) {
                self.0 |= other.0;
            }
        }
    };
}

mask!(WatchMask {
    MODIFY = 0x2,
    CLOSE_WRITE = 0x8,
    MOVED_FROM = 0x40,
    MOVED_TO = 0x80,
    CREATE = 0x100,
    DELETE = 0x200,
    DELETE_SELF = 0x400,
    MOVE_SELF = 0x800,
    ONLYDIR = 0x0100_0000,
});

mask!(EventMask {
    MODIFY = 0x2,
    CLOSE_WRITE = 0x8,
    MOVED_FROM = 0x40,
    MOVED_TO = 0x80,
    CREATE = 0x100,
    DELETE = 0x200,
    DELETE_SELF = 0x400,
    MOVE_SELF = 0x800,
    Q_OVERFLOW = 0x4000,
    IGNORED = 0x8000,
    ISDIR = 0x4000_0000,
});
