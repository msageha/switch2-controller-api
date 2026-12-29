/// enum の全 variant を並べた定数を定義する。並べ忘れた variant があると、match がコンパイルエラーになる。
macro_rules! all_variants {
    ($visibility:vis const $name:ident = [$($variant:ident),+ $(,)?]) => {
        $visibility const $name: [Self; [$(Self::$variant),+].len()] = {
            let _ = |variant: Self| match variant {
                $(Self::$variant => ()),+
            };
            [$(Self::$variant),+]
        };
    };
}

pub(crate) use all_variants;
