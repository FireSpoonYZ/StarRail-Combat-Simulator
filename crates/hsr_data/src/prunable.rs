//! Official ConfigAbility presentation pruning. Preserve native challenge scoring tasks.

use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

/// Pure presentation / VFX / camera / UI / audio task `$type`s.
pub const PRUNABLE_PRESENTATION_TYPES: &[&str] = &[
    "ACNFHAKPMIK",
    "AGPCKNGHOAH",
    "AIGHNCCAJPL",
    "AKNGLJOKHJN",
    "BALFAPGPFGA",
    "BENHFIGIMGL",
    "BHJLLBNDCLL",
    "BJILOCGMKOO",
    "BPFKBEICDAK",
    "CAJDCGPFPBA",
    "CDLPFFIKLOC",
    "CGHBOOLNOOJ",
    "CIDMEPLLPIM",
    "CLMMOEFOCNP",
    "CLPDEPEIOOP",
    "CNLIMBPHJNP",
    // Monster_XP_Elite02_03_Ability.json: split-inheritance meta-scoring (50/100 after SummonMonster)
    "DCMCOOMJFNC",
    "DGLBGFADHII",
    "EJLHBEGHAME",
    "EJPOBFLDHIA",
    "EKGKJDKMOHD",
    "EONGCCMIMIJ",
    "FCCIDFIMONC",
    "FFHMNHPIJNH",
    "FFMONJGCKDI",
    // Monster_W5_Gluttony_00/01: Elation vs Crazy tug-of-war UI indicator
    "FJLJAAFGCBN",
    "GCACHGBMAKD",
    "GJPIDDDMDDK",
    "IFHFADIDGGD",
    // Monster_XP_Elite02_03_Ability.json: PassiveSkill_ScoreAssign meta-scoring weight (34)
    "IHJOIKOLCBG",
    "JONKKMAJCAH",
    "KBFMLFJCDEI",
    "KFNMAKPOCCJ",
    "KJKLEHGFIHI",
    "KLJDOJPBEJC",
    "KOFKLJILCOE",
    "LAPKGFCDPCD",
    "LDJMFMBBDFK",
    "LHOKPKHEBIK",
    "LIGMIDILOAE",
    "LIMGBAHNNIK",
    "LLFEHBKEFDM",
    "LMHLABELCDJ",
    "LODGEMFGOHI",
    "LPMGDCDFOOE",
    "MABKFJCEPFH",
    "MBIADGFPAGK",
    "MFHGBPDJJPE",
    "MHBOBKKNBAP",
    "MJAPKPPJNLF",
    "MMBPCMGMMIH",
    "NGCOKAIKPHC",
    "NGLKHNKNBDC",
    "OAKAGIALIDL",
    "OEPOKOJHKEL",
    "OFNAKNBLMHH",
    "OHONOHOIOJA",
    "OHPBLENCFAK",
    "OPBLGCPAKKI",
    "PBEMMHIOJBO",
    "PHJFJAOILHD",
    "RPG.GameCore.AbortModifierPhasePerform",
    "RPG.GameCore.ActivityElationShowCutIn",
    "RPG.GameCore.AddBuffPerform",
    "RPG.GameCore.AddChallengeBossInfoPanelState",
    "RPG.GameCore.AddGlobalDynamicOffset",
    "RPG.GameCore.AddGlobalDynamicOffsetIgnoreEntity",
    "RPG.GameCore.AddTargetStancePreshowConfig",
    "RPG.GameCore.AlignTargetToTeamCenter",
    "RPG.GameCore.AnimSetParameter",
    "RPG.GameCore.ApplyMonsterPhaseOverrideConfig",
    "RPG.GameCore.AttachPreshowDamageTypeForSkill",
    "RPG.GameCore.AudioSetRTPCValue",
    "RPG.GameCore.AudioSetRTPCValueByRatio",
    "RPG.GameCore.AutoMappingAttachPoint",
    "RPG.GameCore.AvatarIntensityEffect",
    "RPG.GameCore.BattleAudioSwitch",
    "RPG.GameCore.BattleCollegeAimShow",
    "RPG.GameCore.BattlePlayVideo",
    "RPG.GameCore.BlockCameraDitherUpdate",
    "RPG.GameCore.BossInfoBarCustomizedTutorialConfig",
    "RPG.GameCore.CameraFollowEntityTimeScale",
    "RPG.GameCore.ChangeActionEntityToObserveState",
    "RPG.GameCore.ChangeAnimEventConfig",
    "RPG.GameCore.ChangeCharacterConfigParam",
    "RPG.GameCore.ChangeCharacterUIDisplay",
    "RPG.GameCore.ChangeFaceDir",
    "RPG.GameCore.ChangeMonsterHeadIcon",
    "RPG.GameCore.ChangeSkillUIDisplay",
    "RPG.GameCore.ChangeTargetModifierEffectState",
    "RPG.GameCore.CharacterChangeModel",
    "RPG.GameCore.CharacterChangePhase",
    "RPG.GameCore.CharacterDisableLookAt",
    "RPG.GameCore.CharacterPlayVO",
    "RPG.GameCore.CharacterReactionAnimConfig",
    "RPG.GameCore.CharacterReplaceAnimatorController",
    "RPG.GameCore.ClearActionBarHighlightEntity",
    "RPG.GameCore.ClearEntityDamageText",
    "RPG.GameCore.ClearEntityFloatMessage",
    "RPG.GameCore.ClearEntityFollowAttachPoint",
    "RPG.GameCore.ClearTargetTimeSlow",
    "RPG.GameCore.CreateAttachPoint",
    "RPG.GameCore.CreateBattleEventQTEUI",
    "RPG.GameCore.CreateTeamFormationSnapshot",
    "RPG.GameCore.DebugLog",
    "RPG.GameCore.DecoupleParentTransform",
    "RPG.GameCore.DisableCharacterVO",
    "RPG.GameCore.DisableHeadLookAtOverride",
    "RPG.GameCore.EnableEmotion",
    "RPG.GameCore.EnableFieldEffectSoftZOffset",
    "RPG.GameCore.EnableHugeMonsterHalfDither",
    "RPG.GameCore.EnableSpecificModifierSpecialMark",
    "RPG.GameCore.FightFestShowCutIn",
    "RPG.GameCore.FindClosestAttachPoint",
    "RPG.GameCore.FrameCaptureIfNeed",
    "RPG.GameCore.GetGapSecondsForSyncWithBgm",
    "RPG.GameCore.GlobalMainIntensityEffect",
    "RPG.GameCore.GlobalMainIntensityEffectAutoRevert",
    "RPG.GameCore.GlobalTimeSlow",
    "RPG.GameCore.HalfBoomerangProjectileData",
    "RPG.GameCore.HeadLookAt",
    "RPG.GameCore.HideCharacterFilteredEffect",
    "RPG.GameCore.HideEffectByCharacterType",
    "RPG.GameCore.HideEntityForCurrentCamera",
    "RPG.GameCore.HideEntityInActionBarByDelay",
    "RPG.GameCore.HideFieldEffect",
    "RPG.GameCore.HideLevelStage",
    "RPG.GameCore.HideModifierEffect",
    "RPG.GameCore.HideMonsterSkillInViewMode",
    "RPG.GameCore.HideSkillDisplayInfo",
    "RPG.GameCore.HideUI",
    "RPG.GameCore.HighlightEntityActionBar",
    "RPG.GameCore.InitBattleItemProgressInfo",
    "RPG.GameCore.LensDistortionCurveEffect",
    "RPG.GameCore.LevelAudioState",
    "RPG.GameCore.LevelAudioSwitch",
    "RPG.GameCore.LevelAudioTrigger",
    "RPG.GameCore.LinearProjectileData",
    "RPG.GameCore.LockAnimatorSpeed",
    "RPG.GameCore.LockBattleOperation",
    "RPG.GameCore.LockUISkillOperation",
    "RPG.GameCore.LookAt",
    "RPG.GameCore.MakeCharacterHUDVisible",
    "RPG.GameCore.MappingAttachPoint",
    "RPG.GameCore.ModifierAttachEffect",
    "RPG.GameCore.ModifierDetachEffect",
    "RPG.GameCore.ModifierOverrideOnHitEffect",
    "RPG.GameCore.ModifyCharacterOutlineTargetRender",
    "RPG.GameCore.ModifyDefaultTeamFormation",
    "RPG.GameCore.MonsterEnergyBarTutorialConfig",
    "RPG.GameCore.MoveStageOnTargetForward",
    "RPG.GameCore.MoveTeam",
    "RPG.GameCore.MoveToTargetList",
    "RPG.GameCore.MoveToTargetPosition",
    "RPG.GameCore.MuteEntitySound",
    "RPG.GameCore.MuteMonsterLastKill",
    "RPG.GameCore.NotifyFeverTimeInfoChange",
    "RPG.GameCore.NotifyVersusBarQuestChange",
    "RPG.GameCore.OverrideEntityModifierPhaseCamera",
    "RPG.GameCore.OverrideModifierName",
    "RPG.GameCore.OverrideMonsterRankScore",
    "RPG.GameCore.OverrideSelectDarkTeamEntityCamera",
    "RPG.GameCore.OverrideSkillReadyCamera",
    "RPG.GameCore.PauseEntityFollowAttach",
    "RPG.GameCore.PlayCrossHairPreviewFadeIn",
    "RPG.GameCore.PlayMonsterHPBarTween",
    "RPG.GameCore.PlayScreenTransfer",
    "RPG.GameCore.PlayTimeline",
    "RPG.GameCore.PlayVideo",
    "RPG.GameCore.PreloadBattleEvent",
    "RPG.GameCore.PreloadBattleEventByID",
    "RPG.GameCore.RPGColorGradingCurveEffect",
    "RPG.GameCore.RadialBlurCurveEffect",
    "RPG.GameCore.RadialBlurEffect",
    "RPG.GameCore.RefreshChangePhaseUI",
    "RPG.GameCore.RefreshQingQueEnergyBarState",
    "RPG.GameCore.RefreshWeaknessUI",
    "RPG.GameCore.ReleaseCharacterHUDVisibleControl",
    "RPG.GameCore.ReleaseEnvProfile",
    "RPG.GameCore.RemoveChallengeBossInfoPanelState",
    "RPG.GameCore.RemoveEffect",
    "RPG.GameCore.RemoveGlobalTimeSlow",
    "RPG.GameCore.ReplaceFrameCaptureUIByCondition",
    "RPG.GameCore.ResetBattleBGMToStage",
    "RPG.GameCore.ResetCharacterCustomTeamFormation",
    "RPG.GameCore.ResetHeadLookAt",
    "RPG.GameCore.ResetTeammateAttackPerform",
    "RPG.GameCore.RestoreTeamFormationSnapshot",
    "RPG.GameCore.RevertActionEntityToObserveState",
    "RPG.GameCore.SaveModelWhenDead",
    "RPG.GameCore.ScaleCharacterModel",
    "RPG.GameCore.SetActionBarItemAnimatorTrigger",
    "RPG.GameCore.SetActionBarRightDownMiniIcon",
    "RPG.GameCore.SetAttachEffectTimeSlow",
    "RPG.GameCore.SetAttachmentScale",
    "RPG.GameCore.SetAttachmentVisibility",
    "RPG.GameCore.SetAvatarGlobalBuffState",
    "RPG.GameCore.SetBaseHitStateSpeed",
    "RPG.GameCore.SetBattleAchievement",
    "RPG.GameCore.SetBattleBGMState",
    "RPG.GameCore.SetBattleItemProgressInfo",
    "RPG.GameCore.SetBattleTargetDialogOffset",
    "RPG.GameCore.SetBattleUIPanelState",
    "RPG.GameCore.SetBattleUIPauseEnvironmentInfo",
    "RPG.GameCore.SetBossHPStanceChangeType",
    "RPG.GameCore.SetBossPluralityHP",
    "RPG.GameCore.SetBtnBattleHintInfo",
    "RPG.GameCore.SetCamera",
    "RPG.GameCore.SetCameraRootFollow",
    "RPG.GameCore.SetCharacterAlwaysIdleState",
    "RPG.GameCore.SetCharacterAnimFollow",
    "RPG.GameCore.SetCharacterAtlasFaceEmotion",
    "RPG.GameCore.SetCharacterCustomTeamFormation",
    "RPG.GameCore.SetCharacterEffect",
    "RPG.GameCore.SetCharacterEffectMaterialBlock",
    "RPG.GameCore.SetCharacterMaterialEffectEnable",
    "RPG.GameCore.SetCharacterPartsVisibility",
    "RPG.GameCore.SetCharacterScaleFollow",
    "RPG.GameCore.SetCharacterShaderSpeedEnable",
    "RPG.GameCore.SetCharacterShowSummonUI",
    "RPG.GameCore.SetCharacterVisibilityFollow",
    "RPG.GameCore.SetCharacterVisibleInViewMode",
    "RPG.GameCore.SetCloseupShot",
    "RPG.GameCore.SetColliderCenterFollowAttachPoint",
    "RPG.GameCore.SetComfortZoneWidthOverride",
    "RPG.GameCore.SetComponentAssetLoadState",
    "RPG.GameCore.SetCountDownWarning",
    "RPG.GameCore.SetCustomLocationConfig",
    "RPG.GameCore.SetDamageTextStyle",
    "RPG.GameCore.SetDawnsEyeWeatherUI",
    "RPG.GameCore.SetDeathDragonLinjian",
    "RPG.GameCore.SetDeathDragonSkillButtonState",
    "RPG.GameCore.SetDynamicAttachPointEffectAdaptionConfig",
    "RPG.GameCore.SetEffectAnimSpeed",
    "RPG.GameCore.SetEffectAnimatorParameter",
    "RPG.GameCore.SetEffectAnimatorState",
    "RPG.GameCore.SetEffectAnimatorTrigger",
    "RPG.GameCore.SetEffectAutoLayoutScale",
    "RPG.GameCore.SetEffectFrameCaptureMatTex",
    "RPG.GameCore.SetEffectProgress",
    "RPG.GameCore.SetEnergyBarState",
    "RPG.GameCore.SetEntityArtRotation",
    "RPG.GameCore.SetEntityFollowAttachPoint",
    "RPG.GameCore.SetEntityForbidCameraDither",
    "RPG.GameCore.SetEntityForceVisible",
    "RPG.GameCore.SetEntityPosition",
    "RPG.GameCore.SetEntityVisible",
    "RPG.GameCore.SetExcludeInMultiCharacterFormation",
    "RPG.GameCore.SetFaceDirectionLocked",
    "RPG.GameCore.SetGlobalShaderProperty",
    "RPG.GameCore.SetHUDVisible",
    "RPG.GameCore.SetHeadButtonEff",
    "RPG.GameCore.SetHpBreakHint",
    "RPG.GameCore.SetIronTombInfinityHPUI",
    "RPG.GameCore.SetIronTombProgress",
    "RPG.GameCore.SetLayerWeight",
    "RPG.GameCore.SetLocalOffsetAsMoveTarget",
    "RPG.GameCore.SetModifierEffectVisible",
    "RPG.GameCore.SetModifierOverrideNameForStatus",
    "RPG.GameCore.SetMonsterEnergyBarState",
    "RPG.GameCore.SetMonsterHPTotalSeg",
    "RPG.GameCore.SetMonsterHUDType",
    "RPG.GameCore.SetMonsterHUDVisibleType",
    "RPG.GameCore.SetMonsterHitCountEnergyBarState",
    "RPG.GameCore.SetMonsterNameBoardMaxBuffCount",
    "RPG.GameCore.SetMonsterPhasePointPrefab",
    "RPG.GameCore.SetMonsterViewPhase",
    "RPG.GameCore.SetNoShadowCaster",
    "RPG.GameCore.SetOverrideColliderCamera",
    "RPG.GameCore.SetPhainonActionCount",
    "RPG.GameCore.SetPhainonChargePoint",
    "RPG.GameCore.SetPhainonChargePointPreshow",
    "RPG.GameCore.SetShenJunActionBar",
    "RPG.GameCore.SetSignedAngleByTarget",
    "RPG.GameCore.SetSimulationSpeedEnable",
    "RPG.GameCore.SetSkillButtonAdditionalStatus",
    "RPG.GameCore.SetSkillTargetFormationByPos",
    "RPG.GameCore.SetSkillTextDialogType",
    "RPG.GameCore.SetStanceHintEffect",
    "RPG.GameCore.SetSummonerEnergyBarState",
    "RPG.GameCore.SetTargetAlwaysAutoBattle",
    "RPG.GameCore.SetTargetAnimSpeedScale",
    "RPG.GameCore.SetTargetAssetPreloadState",
    "RPG.GameCore.SetTargetCrossHairVisible",
    "RPG.GameCore.SetTargetCustomAssetPreloadState",
    "RPG.GameCore.SetTargetDamageTextVisible",
    "RPG.GameCore.SetTargetEntityFadeWithAnim",
    "RPG.GameCore.SetTargetModelDynamicLoadPriority",
    "RPG.GameCore.SetTeamFormation",
    "RPG.GameCore.SetTeamLockTarget",
    "RPG.GameCore.SetTeamRootOffset",
    "RPG.GameCore.SetTeammateAttackFormation",
    "RPG.GameCore.SetTriggeredFormationAssetAutoCenter",
    "RPG.GameCore.SetUltraSkillAssetPreload",
    "RPG.GameCore.SetViewModeEnabled",
    "RPG.GameCore.ShakeCamera",
    "RPG.GameCore.ShowActionBarEffect",
    "RPG.GameCore.ShowAttackTime",
    "RPG.GameCore.ShowAvatarHUDSpecialEffect",
    "RPG.GameCore.ShowBattleAlert",
    "RPG.GameCore.ShowBattleAvatarPanel",
    "RPG.GameCore.ShowBattleEventButton",
    "RPG.GameCore.ShowBattleEventTips",
    "RPG.GameCore.ShowBattleFeverTimeScreenFire",
    "RPG.GameCore.ShowBattleQTEUI",
    "RPG.GameCore.ShowBattleScreenEffect",
    "RPG.GameCore.ShowBattleSkillEnhanced",
    "RPG.GameCore.ShowBattleTalkBGUI",
    "RPG.GameCore.ShowBattleUI",
    "RPG.GameCore.ShowBattleVersusBarCountDownEffect",
    "RPG.GameCore.ShowBattleWhiteboxText",
    "RPG.GameCore.ShowBonusUIEffect",
    "RPG.GameCore.ShowBossHPValue",
    "RPG.GameCore.ShowBossInfoBar",
    "RPG.GameCore.ShowEntityFloatMessage",
    "RPG.GameCore.ShowEvolveBuildGearSelectInBattle",
    "RPG.GameCore.ShowExpandElationItem",
    "RPG.GameCore.ShowFrameCaptureUI",
    "RPG.GameCore.ShowSkillCutIn",
    "RPG.GameCore.ShowSkillReadyCamera",
    "RPG.GameCore.ShowSkillTextDialog",
    "RPG.GameCore.ShowTargetHPBar",
    "RPG.GameCore.ShowUI",
    "RPG.GameCore.ShowUIPage",
    "RPG.GameCore.ShowUltraSkillAlternative",
    "RPG.GameCore.SkillExecutionStart",
    "RPG.GameCore.SkipPopupUIOffset",
    "RPG.GameCore.SkipTriggerSound",
    "RPG.GameCore.StackAIUpperGroupForSpecified",
    "RPG.GameCore.StackSkillDesc",
    "RPG.GameCore.StackStatusDesc",
    "RPG.GameCore.StartAim",
    "RPG.GameCore.StartBattleQTE",
    "RPG.GameCore.StartEffectAim",
    "RPG.GameCore.StopAim",
    "RPG.GameCore.StopEffectFollow",
    "RPG.GameCore.StopTimeline",
    "RPG.GameCore.SummonPartner",
    "RPG.GameCore.SwitchBattleArea",
    "RPG.GameCore.SwitchBossHeadEffType",
    "RPG.GameCore.SwitchChallengeBossInfoPanelState",
    "RPG.GameCore.SwitchOverrideController",
    "RPG.GameCore.SyncCharLightAndCameraDir",
    "RPG.GameCore.SyncMonsterLightByCameraDir",
    "RPG.GameCore.TargetTimeSlow",
    "RPG.GameCore.TeamAction",
    "RPG.GameCore.TeamLookAt",
    "RPG.GameCore.ToastPile",
    "RPG.GameCore.ToggleHitCountUITop",
    "RPG.GameCore.ToggleSkillPreShow",
    "RPG.GameCore.ToggleSpecialSkillMark",
    "RPG.GameCore.ToggleUITop",
    "RPG.GameCore.TransitEnvProfile",
    "RPG.GameCore.TriggerAdditiveAnimState",
    "RPG.GameCore.TriggerAnimState",
    "RPG.GameCore.TriggerAnimStateOnModifierCustomEvent",
    "RPG.GameCore.TriggerAnimStateWithCallback",
    "RPG.GameCore.TriggerAutoLayoutTransferPerform",
    "RPG.GameCore.TriggerEffect",
    "RPG.GameCore.TriggerEffectList",
    "RPG.GameCore.TriggerEnergyBarEffect",
    "RPG.GameCore.TriggerModelShake",
    "RPG.GameCore.TriggerSound",
    "RPG.GameCore.TriggerSoundInAnim",
    "RPG.GameCore.TriggerUINotify",
    "RPG.GameCore.TriggerUINotifyWithTarget",
    "RPG.GameCore.TriggerUITopEffect",
    "RPG.GameCore.TryStartConnectUltraSkillFrameCapture",
    "RPG.GameCore.TutorialTaskUnlock",
    "RPG.GameCore.UnloadBattleEvent",
    "RPG.GameCore.UpdateMonsterFootIKMode",
    "RPG.GameCore.VCameraConfigChange",
    "RPG.GameCore.VCameraNoiseChange",
    "RPG.GameCore.WaitAbilityStartTimeStamp",
    "RPG.GameCore.WaitAnimEvent",
    "RPG.GameCore.WaitAnimState",
    "RPG.GameCore.WaitCustomString",
    "RPG.GameCore.WaitFor",
    "RPG.GameCore.WaitFrame",
    "RPG.GameCore.WaitFrameForBattleServer",
    "RPG.GameCore.WaitMissionTalkFinish",
    "RPG.GameCore.WaitSecond",
    "RPG.GameCore.WaitSkillPerformAbilityFinish",
    "RPG.GameCore.WaitTimelineFinish",
    "RPG.GameCore.WriteCustomValueToStatistic",
];

fn prunable_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| PRUNABLE_PRESENTATION_TYPES.iter().copied().collect())
}

#[inline]
pub fn is_prunable_type(t: &str) -> bool {
    t.ends_with("ClientOnly") || prunable_set().contains(t)
}

pub fn prune_task_list(tasks: &[Value]) -> Vec<Value> {
    pruned_tasks(tasks.to_vec())
}

fn prune_hook(obj: &mut Map<String, Value>, key: &str) {
    if let Some(Value::Array(tasks)) = obj.get_mut(key) {
        *tasks = pruned_tasks(std::mem::take(tasks));
    }
}

fn retain_objects(
    obj: &mut Map<String, Value>,
    key: &str,
    mut prune: impl FnMut(&mut Map<String, Value>),
) {
    if let Some(Value::Array(items)) = obj.get_mut(key) {
        items.retain_mut(|item| {
            let Some(entry) = item.as_object_mut() else {
                return false;
            };
            prune(entry);
            true
        });
    }
}

const TRIGGER_ANIM_STATE_WITH_MOVE: &str = "RPG.GameCore.TriggerAnimStateWithMove";

fn trigger_anim_event_time(ev_obj: &Map<String, Value>) -> f64 {
    ev_obj
        .get("NormalizedTime")
        .and_then(Value::as_object)
        .filter(|nt| {
            !nt.get("IsDynamic")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .and_then(|nt| nt.get("FixedValue"))
        .and_then(|fv| fv.get("Value"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// Expand a `RPG.GameCore.TriggerAnimStateWithMove` node into its `EventList` tasks
/// ordered by `NormalizedTime` (stable on ties). Returns `None` if the node cannot be
/// expanded safely (e.g. malformed `EventList` or event entry).
pub fn expand_trigger_anim_state_with_move_event_tasks(
    obj: &Map<String, Value>,
) -> Option<Vec<Value>> {
    if obj.get("$type").and_then(Value::as_str) != Some(TRIGGER_ANIM_STATE_WITH_MOVE) {
        return None;
    }
    let Some(event_list) = obj.get("EventList") else {
        return Some(Vec::new());
    };
    if event_list.is_null() {
        return Some(Vec::new());
    }
    let events = event_list.as_array()?;
    let mut sorted = Vec::with_capacity(events.len());
    for ev in events {
        let ev_obj = ev.as_object()?;
        let tasks = match ev_obj.get("TaskList") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(tl)) => tl.as_slice(),
            Some(_) => return None,
        };
        sorted.push((trigger_anim_event_time(ev_obj), tasks));
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    for (_, tasks) in sorted {
        out.extend(tasks.iter().cloned());
    }
    Some(out)
}

fn value_has_trigger_anim_state_with_move(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.get("$type").and_then(Value::as_str) == Some(TRIGGER_ANIM_STATE_WITH_MOVE)
                || map.values().any(value_has_trigger_anim_state_with_move)
        }
        Value::Array(items) => items.iter().any(value_has_trigger_anim_state_with_move),
        _ => false,
    }
}

fn expand_trigger_anim_in_hook(obj: &mut Map<String, Value>, key: &str) {
    if let Some(Value::Array(tasks)) = obj.get_mut(key) {
        if tasks.iter().any(value_has_trigger_anim_state_with_move) {
            *tasks = expand_trigger_anim_in_list(tasks);
        }
    }
}

fn expand_trigger_anim_in_task(item: &Value) -> Value {
    if !value_has_trigger_anim_state_with_move(item) {
        return item.clone();
    }
    let mut cloned = item.clone();
    let Some(obj) = cloned.as_object_mut() else {
        return cloned;
    };
    let t = obj.get("$type").and_then(Value::as_str).unwrap_or("");
    if t == "RPG.GameCore.RandomConfig" || t == "RandomConfig" {
        // RandomConfig.TaskList branches correspond 1-to-1 with OddsList.
        if let Some(Value::Array(branches)) = obj.get_mut("TaskList") {
            for branch in branches.iter_mut() {
                match branch {
                    Value::Array(tasks) => {
                        if tasks.iter().any(value_has_trigger_anim_state_with_move) {
                            *tasks = expand_trigger_anim_in_list(tasks);
                        }
                    }
                    Value::Object(bmap)
                        if bmap.get("$type").and_then(Value::as_str)
                            == Some(TRIGGER_ANIM_STATE_WITH_MOVE) =>
                    {
                        if let Some(expanded) =
                            expand_trigger_anim_state_with_move_event_tasks(bmap)
                        {
                            *branch = Value::Array(expand_trigger_anim_in_list(&expanded));
                        }
                    }
                    _ => {
                        if value_has_trigger_anim_state_with_move(branch) {
                            *branch = expand_trigger_anim_in_task(branch);
                        }
                    }
                }
            }
        }
        return cloned;
    }
    for key in [
        "TaskList",
        "SuccessTaskList",
        "FailedTaskList",
        "FailTaskList",
        "CallbackConfig",
        "OnProjectileHit",
        "OnHit",
        "DefaultTaskList",
        "OnBattleEventCreate",
        "OnSuccess",
        "OnFail",
        "PerformTaskList",
        "OnSelect",
        "OnServantCreate",
        "OnNewAvatarCreate",
    ] {
        expand_trigger_anim_in_hook(obj, key);
    }
    for key in ["CaseList", "CaseTaskList", "Cases", "SequenceList"] {
        if let Some(Value::Array(entries)) = obj.get_mut(key) {
            for entry in entries.iter_mut() {
                if let Some(entry_obj) = entry.as_object_mut() {
                    expand_trigger_anim_in_hook(entry_obj, "TaskList");
                }
            }
        }
    }
    if let Some(Value::Object(seqs)) = obj.get_mut("TemplateParamSequences") {
        for seq_val in seqs.values_mut() {
            match seq_val {
                Value::Array(tasks) => {
                    if tasks.iter().any(value_has_trigger_anim_state_with_move) {
                        *tasks = expand_trigger_anim_in_list(tasks);
                    }
                }
                Value::Object(seq_obj) => expand_trigger_anim_in_hook(seq_obj, "TaskList"),
                _ => {}
            }
        }
    }
    if let Some(child) = obj.get_mut("Task") {
        if child
            .as_object()
            .and_then(|m| m.get("$type"))
            .and_then(Value::as_str)
            != Some(TRIGGER_ANIM_STATE_WITH_MOVE)
            && value_has_trigger_anim_state_with_move(child)
        {
            *child = expand_trigger_anim_in_task(child);
        }
    }
    cloned
}

fn expand_trigger_anim_in_list(tasks: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(tasks.len());
    for item in tasks {
        if let Some(obj) = item.as_object() {
            if obj.get("$type").and_then(Value::as_str) == Some(TRIGGER_ANIM_STATE_WITH_MOVE) {
                if let Some(expanded) = expand_trigger_anim_state_with_move_event_tasks(obj) {
                    out.extend(expand_trigger_anim_in_list(&expanded));
                    continue;
                }
            }
        }
        out.push(expand_trigger_anim_in_task(item));
    }
    out
}

/// Expand `RPG.GameCore.TriggerAnimStateWithMove` nodes in a task list without pruning
/// other presentation tasks or dropping non-object entries. Returns `None` when no
/// `TriggerAnimStateWithMove` node appears anywhere in `tasks`.
pub fn expand_trigger_anim_state_with_move_tasks(tasks: &[Value]) -> Option<Vec<Value>> {
    if !tasks.iter().any(value_has_trigger_anim_state_with_move) {
        return None;
    }
    Some(expand_trigger_anim_in_list(tasks))
}

pub(crate) fn pruned_tasks(tasks: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for mut item in tasks {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let t = obj.get("$type").and_then(Value::as_str).unwrap_or("");
        if t == TRIGGER_ANIM_STATE_WITH_MOVE {
            if let Some(expanded) = expand_trigger_anim_state_with_move_event_tasks(obj) {
                out.extend(pruned_tasks(expanded));
                continue;
            }
        }
        if is_prunable_type(t) {
            continue;
        }
        for key in [
            "TaskList",
            "SuccessTaskList",
            "FailedTaskList",
            "FailTaskList",
            "CallbackConfig",
            "OnProjectileHit",
            "OnHit",
            "DefaultTaskList",
            "OnBattleEventCreate",
            "OnSuccess",
            "OnFail",
        ] {
            prune_hook(obj, key);
        }
        for key in ["CaseList", "CaseTaskList", "SequenceList"] {
            retain_objects(obj, key, |entry| prune_hook(entry, "TaskList"));
        }
        out.push(item);
    }
    out
}

// Unlike optional hooks, template and callback entries always have a task array.
fn prune_entries(obj: &mut Map<String, Value>, key: &str, hook: &str) {
    retain_objects(obj, key, |entry| {
        if let Some(Value::Array(tasks)) = entry.get_mut(hook) {
            *tasks = pruned_tasks(std::mem::take(tasks));
        } else {
            entry.insert(hook.into(), Value::Array(Vec::new()));
        }
    });
}

pub fn prune_modifier_value(mod_val: &Value) -> Value {
    let mut result = mod_val.clone();
    prune_modifier(&mut result);
    result
}

pub(crate) fn prune_modifier(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    prune_entries(obj, "_CallbackList", "CallbackConfig");
    prune_entries(obj, "TaskListTemplate", "TaskList");
    for key in ["OnAbilityPropertyChange", "OnDynamicValueChange"] {
        retain_objects(obj, key, |entry| {
            retain_objects(entry, "Ranges", |range| {
                for hook in ["OnEnterRange", "OnExitRange", "OnChange"] {
                    prune_hook(range, hook);
                }
            });
        });
    }
}

pub fn prune_ability_value(ab_val: &Value) -> Value {
    let mut result = ab_val.clone();
    prune_ability(&mut result);
    result
}

pub(crate) fn prune_ability(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for hook in ["OnStart", "OnAdd"] {
        prune_hook(obj, hook);
    }
    prune_entries(obj, "TaskListTemplate", "TaskList");
    if let Some(Value::Object(mods)) = obj.get_mut("Modifiers") {
        mods.retain(|_, modifier| {
            prune_modifier(modifier);
            modifier.is_object()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn expand_trigger_anim_reuses_time_order_without_global_pruning() {
        let plain = vec![
            json!({"$type": "RPG.GameCore.PlayVideo"}),
            json!("non_object_stub"),
        ];
        assert!(expand_trigger_anim_state_with_move_tasks(&plain).is_none());

        let raw = vec![
            json!({
                "$type": "RPG.GameCore.TriggerAnimStateWithMove",
                "EventList": [
                    {"NormalizedTime": {"FixedValue": {"Value": 0.5}}, "TaskList": [{"Id": 3}]},
                    {"NormalizedTime": {"FixedValue": {"Value": 0.1}}, "TaskList": [{"Id": 1}]},
                    {"NormalizedTime": {"FixedValue": {"Value": 0.1}}, "TaskList": [{"$type": "RPG.GameCore.PlayVideo"}, {"Id": 2}]}
                ]
            }),
            json!({
                "$type": "RPG.GameCore.RandomConfig",
                "OddsList": [1, 1],
                "TaskList": [
                    [{"$type": "RPG.GameCore.TriggerAnimStateWithMove", "EventList": [{"TaskList": [{"Id": 4}]}]}],
                    []
                ]
            }),
        ];
        let expanded = expand_trigger_anim_state_with_move_tasks(&raw).unwrap();
        assert_eq!(
            expanded,
            vec![
                json!({"Id": 1}),
                json!({"$type": "RPG.GameCore.PlayVideo"}),
                json!({"Id": 2}),
                json!({"Id": 3}),
                json!({
                    "$type": "RPG.GameCore.RandomConfig",
                    "OddsList": [1, 1],
                    "TaskList": [[{"Id": 4}], []]
                }),
            ]
        );
        assert!(expand_trigger_anim_state_with_move_tasks(&expanded).is_none());

        let malformed = vec![json!({
            "$type": "RPG.GameCore.TriggerAnimStateWithMove",
            "EventList": 123
        })];
        assert_eq!(
            expand_trigger_anim_state_with_move_tasks(&malformed),
            Some(malformed.clone())
        );
        assert_eq!(prune_task_list(&malformed), malformed);
    }
}
