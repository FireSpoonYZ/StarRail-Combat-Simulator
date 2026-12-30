#!/usr/bin/env bash
# Keep the upstream data gitlink untouched, even when called outside the workspace.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
rev=dde48a7383175f4f12782d145f57c3054d3a5c93
url=https://github.com/DimbreathBot/TurnBasedGameData.git
data=target/tbg-480
data_git() { git -C "$data" -c core.longpaths=true -c core.autocrlf=false "$@"; }

if [[ -L target || -L "$data" || -L "$data/.git" ]]; then
    echo "Refusing a redirected data checkout: $data" >&2
    exit 1
fi
if [[ ! -d "$data/.git" ]]; then
    shopt -s nullglob dotglob
    existing=("$data"/*)
    if (( ${#existing[@]} )); then
        echo "Refusing a nonempty directory without a standalone repository: $data" >&2
        exit 1
    fi
    git init -q "$data"
    data_git remote add origin "$url"
    data_git config remote.origin.promisor true
    data_git config remote.origin.partialclonefilter blob:none
fi
if [[ $(data_git remote get-url origin) != "$url" || -n $(data_git rev-parse --show-prefix) ]]; then
    echo "Unexpected data repository or remote: $data" >&2
    exit 1
fi
status=$(data_git status --porcelain --untracked-files=normal --ignored=matching)
if [[ -n "$status" && "$status" != '?? .cache/' && "$status" != '!! .cache/' ]]; then
    echo "Refusing to change a dirty data checkout: $data" >&2
    exit 1
fi
if ! GIT_NO_LAZY_FETCH=1 data_git cat-file -e "$rev^{commit}" 2>/dev/null; then
    data_git fetch --filter=blob:none --no-tags --depth=1 origin "$rev"
fi
{
    printf '/Config/%s/\n' ConfigAbility ConfigGlobalModifier ConfigGlobalTaskListTemplate ConfigCommonSkillPool ConfigAI ConfigCharacter/{Monster,Avatar,BattleEvent,Servant,ElationBattle}
    printf '%s\n' '/Config/GlobalConfig/GameCoreConstValue.json' '/Config/Level/StageCommonTemplate.json' '!**/*.layout.json' '!**/GridFight/'
    printf '/ExcelOutput/%s.json\n' \
        ActivityAvatar{,Skill}Config AvatarBreakDamage AvatarConfigEnhanced AvatarExRankConfig AvatarGlobalBuffConfig \
        Avatar{Config,MazeBuff,PromotionConfig,RankConfig,SkillConfig,SkillTreeConfig,StatusConfig}{,LD} \
        AvatarServant{,Skill}Config Battle{ConditionConfig,EventConfig,EventData,EventSkillConfig,TargetConfig} \
        ChallengeBoss{ConstValue,GroupConfig,GroupExtra,MazeConfig,MazeExtra,MazeTierce,TargetConfig} \
        Challenge{GeneralConfig,GroupConfig,MazeConfig,MazeGroupExtra,MazeTierce,TargetConfig} \
        ChallengePeak{BossConfig,CommonConst,Config,GroupConfig} ChallengeStory{GroupConfig,GroupExtra,MazeConfig,MazeTierce} \
        ConstValueChallenge{Client,Common} Elation{BasicLevelDamage,BattleConstCommon,BattleLevel,BattleModifiedAvatar,Skill} \
        EliteGroup Equipment{,Promotion,Skill}Config HardLevelGroup InfiniteEliteGroup MazeBuff \
        Monster{,Skill,Status,Template}Config MonsterRandomPool MultiplePathAvatarConfig Relic{,MainAffix,Set,SetSkill,SubAffix}Config \
        Scoring{Config,Group} Stage{Config,InfiniteGroup,InfiniteMonsterGroup,InfiniteWaveConfig,InvasionBuff,InvasionConfig,MonsterInvasionParam} \
        StatusConfig{,LD} StrongChallengeStage
} | data_git sparse-checkout set --no-cone --stdin
data_git checkout --detach "$rev"
