# 由固定版本的 vgmstream C 源码重建 GX4 需要的 Vorbis setup 数据。
# 上游：vgmstream 3a833c7bde6b2dab5f6051aa0863cb475e54acf7
# src/coding/libs/vorbis_codebooks_fsb.h
# 用法：pwsh scripts/generate-gx4-setup.ps1 -HeaderPath <本地上游头文件> [-Check]
param(
    [Parameter(Mandatory = $true)][string]$HeaderPath,
    [switch]$Check
)

$ErrorActionPreference = 'Stop'
$source = [IO.File]::ReadAllText([IO.Path]::GetFullPath($HeaderPath))
$target = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\crates\vnab-unity\src\setup_packets.rs'))

# 文件名是 FSB 扩展头中的 setup ID；校验值对应固定上游数组及旧版 .bin。
$packets = @(
    @('08474b3b', '2F9C29CBE8A43E178BEEF95C088E0D937654EA5A0C3E8CFFC5BE92E26C35BB76'),
    @('1751f4d5', '47B216FC417B989395638F886BAC221D1EBB8B7E650354103CC16290F4F45C97'),
    @('203c9fa1', 'E26064A21A8C71D279E354671F1C1CC2CF4059F9B5BFEC189535533E7881368F'),
    @('41e240a0', '7AAFE0406E68FE8B891AD97F8166D3E842CA82BCF8B1D2D56DBC6929CE21B90E'),
    @('5d041107', '095E553902B7A6C0537BA34E9135EFB32FFA4FED7720AC9214D6B37E9CC9CD83'),
    @('61f44196', '1A6785F8C979186C86ECEE059A76609E6F44CDFBD7E9CD6BA6361F5BDB019A92'),
    @('6b88bd52', '00830733C1983D78A0C4310D04CE6D80EC6077C73FF9464A86D10E1E97A49A06'),
    @('782ee3ee', '15204C180B5425DE9E2C6402ED9A8487300943ED8013AC3EA63E5F073011A732'),
    @('7d121031', '023026AF6B7BE8C178826ACEBB1E2C63BF7EE2C1493F921C4283C587EA75752E'),
    @('84199294', '1A538FBFDA10BC3A99613E71EA1D384A93972B59BA85D761C517DFA65AA28F0E'),
    @('b720b682', '83F7859A3E68523C27A844105AF037AA37D24871CD0D001F2487584EF60AD07C'),
    @('d6e0bbd4', '8CE3CCD2C59CB6FDBEB24FE940CEB55974FB5822337FC8988803FFBF08156CB1'),
    @('d8220d13', 'E2CC08E0A8E12AF4C1A16346427A5CAA9108553B1BB8A137C7502AB880FC6A37'),
    @('dddcadec', '15CADC93342FA97767632352B23B1539AD2CEB87874F20CB8DFB450A9AD9CDE8'),
    @('f20a3571', '876630ACE3063CFCF5C3A9CFE85997C3E94B7EC48AF607A4F873AAB22D725ED9')
)

$lines = [Collections.Generic.List[string]]::new()
$lines.Add('// 此文件由 scripts/generate-gx4-setup.ps1 生成；修改数据请重跑脚本。')
$lines.Add('// 来源：vgmstream 3a833c7bde6b2dab5f6051aa0863cb475e54acf7')
$lines.Add('// src/coding/libs/vorbis_codebooks_fsb.h；许可见 ../data/LICENSE.vgmstream。')
$lines.Add('// 每个数组是 Vorbis type-5 setup packet 的原始位流；ID 是 FSB 中的 CRC32。')
$lines.Add('')

foreach ($row in $packets) {
    $id, $expectedHash = $row
    $pattern = 'static const uint8_t vcb_' + [regex]::Escape($id) + '\[\] = \{(?<data>.*?)\};'
    $entry = [regex]::Match($source, $pattern, [Text.RegularExpressions.RegexOptions]::Singleline)
    if (-not $entry.Success) { throw "上游源码缺少 setup ID $id" }
    $hex = [regex]::Matches($entry.Groups['data'].Value, '0x([0-9a-fA-F]{2})')
    $bytes = [byte[]]@($hex | ForEach-Object { [Convert]::ToByte($_.Groups[1].Value, 16) })
    if ($bytes.Length -lt 7 -or [Text.Encoding]::ASCII.GetString($bytes, 0, 7) -ne ([char]5 + 'vorbis')) {
        throw "setup ID $id 不是 Vorbis type-5 头包"
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $actualHash = [Convert]::ToHexString($sha.ComputeHash($bytes)) } finally { $sha.Dispose() }
    if ($actualHash -ne $expectedHash) { throw "setup ID $id 的 SHA-256 不匹配：$actualHash" }
    $lines.Add("// FSB setup ID 0x$id · $($bytes.Length) 字节 · SHA-256 $actualHash")
    $lines.Add("static PACKET_$($id.ToUpperInvariant()): &[u8] = &[")
    for ($offset = 0; $offset -lt $bytes.Length; $offset += 16) {
        $last = [Math]::Min($offset + 15, $bytes.Length - 1)
        $values = ($bytes[$offset..$last] | ForEach-Object { '0x{0:x2}' -f $_ }) -join ', '
        $lines.Add(('    {0}, // +0x{1:x4}' -f $values, $offset))
    }
    $lines.Add('];')
    $lines.Add('')
}

$lines.Add('pub(crate) fn packet(id: u32) -> Option<&''static [u8]> {')
$lines.Add('    Some(match id {')
foreach ($row in $packets) {
    $id = $row[0]
    $lines.Add("        0x$id => PACKET_$($id.ToUpperInvariant()),")
}
$lines.Add('        _ => return None,')
$lines.Add('    })')
$lines.Add('}')
$generated = ($lines -join "`n") + "`n"

if ($Check) {
    if (-not [IO.File]::Exists($target) -or [IO.File]::ReadAllText($target) -ne $generated) {
        throw "生成结果与 $target 不一致"
    }
    "已核对 $($packets.Count) 个 setup packet，源码与上游逐字节一致。"
} else {
    [IO.File]::WriteAllText($target, $generated, [Text.UTF8Encoding]::new($false))
    "已生成 $target（$($packets.Count) 个 setup packet）。"
}
