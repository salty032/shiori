import type { ShioriApi } from './api'

// 動画（録画クリップ・トリミング）の型・チャンネル。api.ts と分けてあるのはファイルの
// 大きさのためで、実際に公開される形は下の AppApi（ShioriApi と VideoApi の合成）。
// トリミングの失敗の符丁。画面（VideoTrimmer の TRIM_ERROR_KEY）が文言に置き換える。**ここに足したら
// 画面の表にも足す**（足さないと typecheck で落ちる）。符丁でない失敗は ffmpeg の生のメッセージが入る。
export type TrimErrorCode = 'invalid_id' | 'invalid_in' | 'invalid_out' | 'already_trimming' | 'not_found' | 'path_error'
export type TrimVideoResult = { ok: true; newId: number } | { ok: false; error: TrimErrorCode | (string & {}) }

/**
 * コマ 1 つの確からしさ。素材のコマ表（video_frames）がある録画クリップにだけ付く。
 *
 * **コマ送りで絵が変わらないこと自体が測定結果**（アニメのコマ打ち）なので、変わらなかった
 * 理由が「素材がその絵を保持していた」のか「こちらが撮り逃して直前の絵を流用している」のか
 * を画面で区別できないと、黙って誤らせる。枚数の合計は詳細パネルに出しているが、合計だけでは
 * 「どこかに N コマ嘘がある」としか言えないため、コマ単位でも持ち回る。
 *
 * 数値コードで持つのは 1 クリップで千数百要素になるため（DB の encodeFrames と同じ判断）。
 */
export const FRAME_QUALITY = {
  /** そのコマ専用の絵を撮れている */
  captured: 0,
  /**
   * 専用の絵が撮れておらず、直前のコマの絵を出している。
   *
   * **前後の絵が同じでも違っても、ここは同じ扱いにする。** 絵が無い以上、そこに何が
   * 入っていたか（1 コマだけ差し込まれたショックコマなど）は決められない。前後が違うと
   * 分かっている方が「確実に外している」だけで、**どちらも保証できない点は同じ**。
   * 検証結果（verified）はデータには残すが、画面では分けない（2026-08-26）。
   */
  reused: 1,
  /**
   * 2 は欠番。かつて「流用だが前後の絵が同一と検証済み＝数え方に影響しない」を灰色で
   * 出していたが、**前後が同じでも間の 1 コマだけ違う（ショックコマ）可能性は、絵が無い
   * 以上どうやっても消えない。** 確定できないことを確定したように見せていたので廃止した
   * （2026-08-26）。verified === 'same' は流用として扱う。
   */
  /** 3 は欠番。かつての「要確認」（流用で前後の絵が違う）は reused に統合した。 */
  /**
   * ファイル内の別のコマを指している疑いがある＝出ている絵が、この素材コマの絵とは限らない。
   *
   * 表全体を捨てる代わりの印（StoredFrame.misaligned）。**流用より重い**——流用は
   * 「絵が無いので直前を出している」と分かっているが、こちらは出ている絵が何なのか分からない。
   */
  misaligned: 4,
} as const
export type FrameQuality = (typeof FRAME_QUALITY)[keyof typeof FRAME_QUALITY]

// 抜け・未取得がこの割合を超えたら、場所を指さずクリップ全体の話にする。
// **同じ録画で、画面のどこか 1 つだけ赤くなる状態を作らないため値は 1 か所にしか置かない**
// （ビューアのコマ表示・詳細パネル・トリマー・タイムシートの可否が同じ定数を読む）。
//
// レンダラー側（frameTable.ts）から共通側へ移したのは、タイムシートの可否判定（shared/
// timesheet.ts）が同じ数字で決まるようにするため。**ボタンが出るかどうかと、画面が赤く
// なるかどうかが別の数字で決まっていると、「赤いのに出せる／出せないのに白い」が起きる。**
export const SEVERE_FRAME_RATIO = 0.05

/** クリップのコマ送りに必要な情報一式。 */
export interface ClipGap {
  /** この添字のコマの「次」に抜けがある */
  afterIndex: number
  /** 抜けているコマ数 */
  missing: number
  /**
   * その枚数に裏が取れているか。
   *
   * true は「合成へ送られたコマの累積数（rVFC の presentedFrames）と、時刻から出した推定が
   * 一致した」。false は推定だけで、**旧版の拡張で撮ったクリップは全部こちら**になる。
   *
   * **枚数が 1 違うと、そこから下のコマ番号が全部ずれる**（タイムシートは秒ではなくコマの
   * 通し番号を記録している）。推定を確定として出すと黙って誤らせるので、画面で分ける。
   */
  measured: boolean
  /**
   * 左右に残った絵のあいだだけにある、素材の抜けコマ数（一定周期の素材時刻、通知、録画画像から判定）。
   * `missing` は通知欠落数なので、2 コマ打ちの境界をまたぐとこの値より 1 大きくなりうる。
   * 無い場合は位置の数が不明。0 は通知だけ抜けて素材時刻が連続した場合。
   */
  animeMissing?: number
}

/**
 * トリミングの進み具合。
 *
 * **2 段に分けるのは、焼き直しが終わっても作業が残るから。** 元とトリム後の両方を
 * デコードしてコマ表を引き継ぐため、ffmpeg が 100% に着いた後にも数秒かかる。
 * そこを「100%」と出すと、終わったのに固まったようにしか見えない。
 */
export interface TrimProgress {
  /** 焼き直しの進み具合（0〜1）。phase が 'finish' のときは 1 */
  ratio: number
  /** encode: 焼き直し中 / finish: 焼き直しは済み、登録とコマ表の引き継ぎ中 */
  phase: 'encode' | 'finish'
}

export interface ClipFrames {
  /** 録画範囲内に一時停止または素材の再生位置の移動がある。 */
  interrupted?: boolean
  /** 録画ファイルの先頭・末尾フレームの開始秒。停止区間は素材のコマ表からはみ出すことがある。 */
  filePtsRange?: [number, number]
  /** Tauri で、入力時と保存時の素材コマの並びが同じか確かめる。 */
  rowKey?: string
  /** 1 コマずつの時刻（秒・非減少）。撮り逃したコマは直前と同じ値になる */
  pts: number[]
  /**
   * 1 コマずつの長さ（秒）。**録画ファイル側の実測**で、そのコマの次に記録されている
   * ファイルのコマまでの差。
   *
   * **なぜ要るか。** コマを確実に表示させるシーク先は「そのコマの表示区間の中」でなければ
   * ならない。pts だけを持つ側（アプリ）は次の *行* までしか見えず、抜けをまたぐと行と行の
   * 間が広く空く。そこの中間を狙うと**抜けの中のコマに着地し、番号と違う絵が出る**
   * （id=297 の番号 323 で、13.404 と 13.559 の中間 13.4815 → ファイルのコマ 687 に着いていた）。
   * 長さはこちら側にしか無い（getVideoFramePts が返す全コマの時刻）ので、ここで渡す。
   *
   * 省略可。古い取得結果には無いので、無ければ従来どおり次の行までの中間で代用する。
   */
  dur?: number[]
  /**
   * 素材のコマ表に基づくか。
   *
   * true なら 1 要素＝素材の 1 コマ。false は退避経路で、ファイルに記録されたフレームを
   * そのまま並べたもの（取り込み動画では素材のコマと一致するが、録画クリップでは画面
   * キャプチャの供給レートの産物であり素材のコマとは対応しない）。
   */
  sourceBased: boolean
  /** pts と同じ長さ。sourceBased が false のときは空（コマ単位の確からしさが分からない） */
  quality: FrameQuality[]
  /**
   * 表から抜けている区間（ページがコマを描かず、知らせも来なかったところ）。
   *
   * **撮り逃し（quality の流用）とは別物。** あちらは「コマはあるが専用の絵が無い」だが、
   * こちらは**表に行すら無い**ので、コマ送りするとその区間がまるごと飛ぶ。枚数にも割合にも
   * 現れないため、画面に出さないと気づけない（実害はこちらの方が大きい）。
   *
   * afterIndex は pts の添字で、「そのコマの次に missing コマぶん抜けている」を表す。
   * sourceBased が false のときは空（素材のコマ単位でないので抜けを数えられない）。
   */
  gaps?: ClipGap[]
  /**
   * 絵と素材のコマの対応を確認できていない録画か。控えの絵が無く、録画の遅れも割り出せなかったもの。
   * 全体が 1 コマ以上ずれている可能性があるので、fps によらず「精度保証外」と出す。
   */
  unconfirmed?: boolean
}

export interface VideoApi {
  setClipHotkey: (hotkey: string) => Promise<boolean>
  setReplayHotkey?: (hotkey: string) => Promise<boolean>
  getClipFrames: (imageId: number) => Promise<ClipFrames>
  getTimelineStrip: (imageId: number, count: number) => Promise<string | null>
  /** Returns whether the saved image has an original playback time. */
  saveClipStill?: (imageId: number, seconds: number, row: number | null) => Promise<boolean>
  trimVideo: (imageId: number, inSec: number, outSec: number, removeAudio: boolean, wholeClip?: boolean) => Promise<TrimVideoResult>
  /**
   * トリミングの進み具合を受け取る。戻り値を呼ぶと購読をやめる。
   *
   * 焼き直しは尺次第で数十秒かかる。**待たせるなら、進んでいることが画面から読めること**
   * （以前は「トリミング中...」だけで、止まったのか進んでいるのか区別が付かなかった）。
   */
  onTrimProgress: (cb: (progress: TrimProgress) => void) => () => void
}

/**
 * preload が実際に window.api として公開する形。
 *
 * VideoApi を ShioriApi へ宣言マージしない代わりに、**合成した型に名前を
 * 付けてここへ置く**。renderer 側のグローバル宣言・preload の実装・video/ からの参照が
 * すべてこの 1 つを見るので、動画メソッドを preload から落とせば renderer のコンパイルが
 * 落ちる。以前は renderer 側のグローバルが ShioriApi のみで、video/ が
 * `as unknown as ShioriApi & VideoApi` で迂回していたため、preload から動画 API が
 * 消えても型検査は素通りしていた（実行時に undefined になって初めて分かる）。
 */
export type AppApi = ShioriApi & VideoApi

export const VIDEO_CH = {
  clipSetHotkey: 'clip:setHotkey',
  videoGetClipFrames: 'video:getClipFrames',
  videoGetTimelineStrip: 'video:getTimelineStrip',
  videoTrim: 'video:trim',
  videoTrimProgress: 'video:trimProgress',
} as const
