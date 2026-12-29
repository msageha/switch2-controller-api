/// enum の variant とその名前の一覧から、全 variant の `ALL` と、名前を返す method を定義する。一覧に無い variant があると
/// method の match がコンパイルエラーになるので、`ALL` に足し忘れない。
macro_rules! named_variants {
    (
        $(#[$attribute:meta])*
        $visibility:vis fn $method:ident {
            $($variant:ident => $name:literal),+ $(,)?
        }
    ) => {
        $visibility const ALL: [Self; [$($name),+].len()] = [$(Self::$variant),+];

        $(#[$attribute])*
        $visibility fn $method(self) -> &'static str {
            match self {
                $(Self::$variant => $name),+
            }
        }
    };
}

pub(crate) use named_variants;
