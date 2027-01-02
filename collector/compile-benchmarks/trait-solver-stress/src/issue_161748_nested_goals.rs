#![allow(dead_code)]

// Reproduction of rust-lang/rust#161748
// this is designed to show memory growth due to NestedGoals maps when there is a cycle.

// Wrapped in a function to avoid rust-lang/rust#162274, which will cause an OOM when this is run through rustdoc.
// Remove once that is fixed.
fn check() {
    struct R<const L: usize, const J: usize>(Box<Self>);

    #[rustfmt::skip] // Keep compact
    struct Row<const L: usize>(
        R<L, 1>, R<L, 2>, R<L, 3>, R<L, 4>, R<L, 5>, R<L, 6>, R<L, 7>, R<L, 8>, R<L, 9>, R<L, 10>,
        R<L, 11>, R<L, 12>, R<L, 13>, R<L, 14>, R<L, 15>, R<L, 16>, R<L, 17>, R<L, 18>, R<L, 19>, R<L, 20>,
        R<L, 21>, R<L, 22>, R<L, 23>, R<L, 24>, R<L, 25>, R<L, 26>, R<L, 27>, R<L, 28>, R<L, 29>, R<L, 30>,
        R<L, 31>, R<L, 32>, R<L, 33>, R<L, 34>, R<L, 35>, R<L, 36>, R<L, 37>, R<L, 38>, R<L, 39>, R<L, 40>,
        R<L, 41>, R<L, 42>, R<L, 43>, R<L, 44>, R<L, 45>, R<L, 46>, R<L, 47>, R<L, 48>, R<L, 49>, R<L, 50>,
        R<L, 51>, R<L, 52>, R<L, 53>, R<L, 54>, R<L, 55>, R<L, 56>, R<L, 57>, R<L, 58>, R<L, 59>, R<L, 60>,
        R<L, 61>, R<L, 62>, R<L, 63>, R<L, 64>, R<L, 65>, R<L, 66>, R<L, 67>, R<L, 68>, R<L, 69>, R<L, 70>,
        R<L, 71>, R<L, 72>, R<L, 73>, R<L, 74>, R<L, 75>, R<L, 76>, R<L, 77>, R<L, 78>, R<L, 79>, R<L, 80>,
        R<L, 81>, R<L, 82>, R<L, 83>, R<L, 84>, R<L, 85>, R<L, 86>, R<L, 87>, R<L, 88>, R<L, 89>, R<L, 90>,
        R<L, 91>, R<L, 92>, R<L, 93>, R<L, 94>, R<L, 95>, R<L, 96>, R<L, 97>, R<L, 98>, R<L, 99>, R<L, 100>,
        R<L, 101>, R<L, 102>, R<L, 103>, R<L, 104>, R<L, 105>, R<L, 106>, R<L, 107>, R<L, 108>, R<L, 109>, R<L, 110>,
        R<L, 111>, R<L, 112>, R<L, 113>, R<L, 114>, R<L, 115>, R<L, 116>, R<L, 117>, R<L, 118>, R<L, 119>, R<L, 120>,
        R<L, 121>, R<L, 122>, R<L, 123>, R<L, 124>, R<L, 125>, R<L, 126>, R<L, 127>, R<L, 128>, R<L, 129>, R<L, 130>,
        R<L, 131>, R<L, 132>, R<L, 133>, R<L, 134>, R<L, 135>, R<L, 136>, R<L, 137>, R<L, 138>, R<L, 139>, R<L, 140>,
        R<L, 141>, R<L, 142>, R<L, 143>, R<L, 144>, R<L, 145>, R<L, 146>, R<L, 147>, R<L, 148>, R<L, 149>, R<L, 150>,
        R<L, 151>, R<L, 152>, R<L, 153>, R<L, 154>, R<L, 155>, R<L, 156>, R<L, 157>, R<L, 158>, R<L, 159>, R<L, 160>,
        R<L, 161>, R<L, 162>, R<L, 163>, R<L, 164>, R<L, 165>, R<L, 166>, R<L, 167>, R<L, 168>, R<L, 169>, R<L, 170>,
        R<L, 171>, R<L, 172>, R<L, 173>, R<L, 174>, R<L, 175>, R<L, 176>, R<L, 177>, R<L, 178>, R<L, 179>, R<L, 180>,
        R<L, 181>, R<L, 182>, R<L, 183>, R<L, 184>, R<L, 185>, R<L, 186>, R<L, 187>, R<L, 188>, R<L, 189>, R<L, 190>,
        R<L, 191>, R<L, 192>, R<L, 193>, R<L, 194>, R<L, 195>, R<L, 196>, R<L, 197>, R<L, 198>, R<L, 199>, R<L, 200>,
    );

    struct S1(Row<1>);
    struct S2(S1, Row<2>);
    struct S3(S2, Row<3>);
    struct S4(S3, Row<4>);
    struct S5(S4, Row<5>);
    struct S6(S5, Row<6>);
    struct S7(S6, Row<7>);
    struct S8(S7, Row<8>);
    struct S9(S8, Row<9>);
    struct S10(S9, Row<10>);
    struct S11(S10, Row<11>);
    struct S12(S11, Row<12>);
    struct S13(S12, Row<13>);
    struct S14(S13, Row<14>);
    struct S15(S14, Row<15>);
    struct S16(S15, Row<16>);
    struct S17(S16, Row<17>);
    struct S18(S17, Row<18>);
    struct S19(S18, Row<19>);
    struct S20(S19, Row<20>);
    struct S21(S20, Row<21>);
    struct S22(S21, Row<22>);
    struct S23(S22, Row<23>);
    struct S24(S23, Row<24>);
    struct S25(S24, Row<25>);
    struct S26(S25, Row<26>);
    struct S27(S26, Row<27>);
    struct S28(S27, Row<28>);
    struct S29(S28, Row<29>);
    struct S30(S29, Row<30>);
    struct S31(S30, Row<31>);
    struct S32(S31, Row<32>);
    struct S33(S32, Row<33>);
    struct S34(S33, Row<34>);
    struct S35(S34, Row<35>);
    struct S36(S35, Row<36>);
    struct S37(S36, Row<37>);
    struct S38(S37, Row<38>);
    struct S39(S38, Row<39>);
    struct S40(S39, Row<40>);
    struct S41(S40, Row<41>);
    struct S42(S41, Row<42>);
    struct S43(S42, Row<43>);
    struct S44(S43, Row<44>);
    struct S45(S44, Row<45>);
    struct S46(S45, Row<46>);
    struct S47(S46, Row<47>);
    struct S48(S47, Row<48>);
    struct S49(S48, Row<49>);
    struct S50(S49, Row<50>);
    struct S51(S50, Row<51>);
    struct S52(S51, Row<52>);
    struct S53(S52, Row<53>);
    struct S54(S53, Row<54>);
    struct S55(S54, Row<55>);
    struct S56(S55, Row<56>);
    struct S57(S56, Row<57>);
    struct S58(S57, Row<58>);
    struct S59(S58, Row<59>);
    struct S60(S59, Row<60>);
    struct S61(S60, Row<61>);
    struct S62(S61, Row<62>);
    struct S63(S62, Row<63>);
    struct S64(S63, Row<64>);
    struct S65(S64, Row<65>);
    struct S66(S65, Row<66>);
    struct S67(S66, Row<67>);
    struct S68(S67, Row<68>);
    struct S69(S68, Row<69>);
    struct S70(S69, Row<70>);
    struct S71(S70, Row<71>);
    struct S72(S71, Row<72>);
    struct S73(S72, Row<73>);
    struct S74(S73, Row<74>);
    struct S75(S74, Row<75>);
    struct S76(S75, Row<76>);
    struct S77(S76, Row<77>);
    struct S78(S77, Row<78>);
    struct S79(S78, Row<79>);
    struct S80(S79, Row<80>);
    struct S81(S80, Row<81>);
    struct S82(S81, Row<82>);
    struct S83(S82, Row<83>);
    struct S84(S83, Row<84>);
    struct S85(S84, Row<85>);
    struct S86(S85, Row<86>);
    struct S87(S86, Row<87>);
    struct S88(S87, Row<88>);
    struct S89(S88, Row<89>);
    struct S90(S89, Row<90>);
    struct S91(S90, Row<91>);
    struct S92(S91, Row<92>);
    struct S93(S92, Row<93>);
    struct S94(S93, Row<94>);
    struct S95(S94, Row<95>);
    struct S96(S95, Row<96>);
    struct S97(S96, Row<97>);
    struct S98(S97, Row<98>);
    struct S99(S98, Row<99>);
    struct S100(S99, Row<100>);

    fn assert_send<T: Send>() {}
    assert_send::<S100>();
}
