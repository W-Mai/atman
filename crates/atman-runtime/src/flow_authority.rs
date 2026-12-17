use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::event::FlowRunId;
use crate::tool::Tier;
use crate::trust::{
    ExecutionPolicy, PolicyAction, PolicyEscalation, PolicyResolution, RiskKind, TrustConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationKind {
    Root,
    Instance,
    InlineSubflow,
    SpawnSync,
    SpawnAsync,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowExecutionState {
    Running,
    BlockedOnDescendants {
        child_run_counts: HashMap<FlowRunId, usize>,
    },
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildWorkspaceAuthority {
    Inherit,
    Narrow(PathBuf),
    TrustedDelegation(PathBuf),
}

/// Filesystem authority is independent of the directory used to resolve paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "root", rename_all = "snake_case")]
pub enum FilesystemScope {
    /// Records without an explicit scope retain their original directory ceiling.
    #[default]
    Workspace,
    Unrestricted,
    Directory(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "RawEffectiveAuthority")]
pub struct EffectiveAuthority {
    pub execution_policy: ExecutionPolicy,
    pub allowed_tiers: [bool; 5],
    pub allowed_risks: BTreeSet<RiskKind>,
    pub tier_ceiling: [PolicyAction; 5],
    pub risk_ceiling: [PolicyAction; 9],
    pub shell: bool,
    pub permission_management: bool,
    pub workspace_root: Option<PathBuf>,
    #[serde(default)]
    pub filesystem_scope: FilesystemScope,
}

#[derive(serde::Deserialize)]
struct RawEffectiveAuthority {
    execution_policy: ExecutionPolicy,
    allowed_tiers: [bool; 5],
    allowed_risks: BTreeSet<RiskKind>,
    tier_ceiling: [PolicyAction; 5],
    risk_ceiling: Vec<PolicyAction>,
    shell: bool,
    permission_management: bool,
    workspace_root: Option<PathBuf>,
    #[serde(default)]
    filesystem_scope: FilesystemScope,
}

impl From<RawEffectiveAuthority> for EffectiveAuthority {
    fn from(raw: RawEffectiveAuthority) -> Self {
        let mut allowed_risks = raw.allowed_risks;
        let risk_ceiling = match raw.risk_ceiling.len() {
            9 => raw.risk_ceiling.try_into().unwrap(),
            8 => {
                let is_read_only = raw.risk_ceiling[1..8]
                    .iter()
                    .all(|action| *action == PolicyAction::Deny);
                let extra = if is_read_only {
                    PolicyAction::Deny
                } else {
                    allowed_risks.insert(RiskKind::CrossHost);
                    PolicyAction::Auto
                };
                [
                    raw.risk_ceiling[0],
                    raw.risk_ceiling[1],
                    raw.risk_ceiling[2],
                    raw.risk_ceiling[3],
                    raw.risk_ceiling[4],
                    raw.risk_ceiling[5],
                    raw.risk_ceiling[6],
                    raw.risk_ceiling[7],
                    extra,
                ]
            }
            6 => {
                // Upgrade legacy 6-slot records while preserving read-only denial ceilings.
                let is_read_only = raw.risk_ceiling[1..6]
                    .iter()
                    .all(|action| *action == PolicyAction::Deny);
                let extra = if is_read_only {
                    PolicyAction::Deny
                } else {
                    allowed_risks.insert(RiskKind::CrossSession);
                    allowed_risks.insert(RiskKind::CrossProject);
                    allowed_risks.insert(RiskKind::CrossHost);
                    PolicyAction::Auto
                };
                [
                    raw.risk_ceiling[0],
                    raw.risk_ceiling[1],
                    raw.risk_ceiling[2],
                    raw.risk_ceiling[3],
                    raw.risk_ceiling[4],
                    raw.risk_ceiling[5],
                    extra,
                    extra,
                    extra,
                ]
            }
            _ => [PolicyAction::Deny; 9],
        };
        Self {
            execution_policy: raw.execution_policy,
            allowed_tiers: raw.allowed_tiers,
            allowed_risks,
            tier_ceiling: raw.tier_ceiling,
            risk_ceiling,
            shell: raw.shell,
            permission_management: raw.permission_management,
            workspace_root: raw.workspace_root,
            filesystem_scope: raw.filesystem_scope,
        }
    }
}

impl EffectiveAuthority {
    pub fn root(_trust: &TrustConfig, shell: bool, workspace_root: Option<PathBuf>) -> Self {
        let risks = all_risks();
        Self {
            // Session trust is evaluated per invocation. Root authority records
            // structural ceilings only, so a user policy change is not frozen at
            // flow start while delegated child restrictions remain monotonic.
            execution_policy: ExecutionPolicy::Unrestricted,
            allowed_tiers: [true; 5],
            allowed_risks: risks.into_iter().collect(),
            tier_ceiling: [PolicyAction::Auto; 5],
            risk_ceiling: [PolicyAction::Auto; 9],
            shell,
            // The session root is the trust boundary for permission decisions.
            // Child authorities can only retain this bit through intersection.
            permission_management: true,
            workspace_root,
            filesystem_scope: FilesystemScope::Unrestricted,
        }
    }

    pub fn filesystem_root(&self) -> Option<&Path> {
        match &self.filesystem_scope {
            FilesystemScope::Workspace => self.workspace_root.as_deref(),
            FilesystemScope::Unrestricted => None,
            FilesystemScope::Directory(root) => Some(root),
        }
    }

    /// Restrict an invocation to read/search tiers and existing filesystem read authority. Entries must also limit exposed tool names: a tier alone does not describe every tool's effects.
    pub fn read_only(&self) -> Self {
        let mut authority = self.clone();
        authority.execution_policy = ExecutionPolicy::Controlled;
        authority.allowed_tiers[2..].fill(false);
        authority.tier_ceiling[2..].fill(PolicyAction::Deny);
        authority
            .allowed_risks
            .retain(|risk| *risk == RiskKind::WorkspaceExternal);
        for risk in all_risks() {
            if risk != RiskKind::WorkspaceExternal {
                authority.risk_ceiling[risk_index(risk)] = PolicyAction::Deny;
            }
        }
        authority.shell = false;
        authority.permission_management = false;
        authority
    }

    fn intersect_filesystem(
        &self,
        requested: Option<&Path>,
    ) -> Result<FilesystemScope, &'static str> {
        let canonical = crate::fs_access::canonicalize_stable;
        let root = match (self.filesystem_root(), requested) {
            (None, None) => return Ok(FilesystemScope::Unrestricted),
            (Some(root), None) | (None, Some(root)) => canonical(root),
            (Some(parent), Some(requested)) => {
                let parent = canonical(parent);
                let requested = canonical(requested);
                if requested.starts_with(&parent) {
                    requested
                } else if parent.starts_with(&requested) {
                    parent
                } else {
                    return Err("filesystem authority scopes do not overlap");
                }
            }
        };
        Ok(FilesystemScope::Directory(root))
    }

    /// Apply a host-authorized checkout or project binding without widening capabilities.
    pub(crate) fn with_trusted_workspace(mut self, workspace_root: Option<PathBuf>) -> Self {
        let previous = self.filesystem_root().map(Path::to_path_buf);
        self.workspace_root =
            workspace_root.map(|root| crate::fs_access::canonicalize_stable(&root));
        self.filesystem_scope = previous.map_or(FilesystemScope::Unrestricted, |root| {
            FilesystemScope::Directory(self.workspace_root.clone().unwrap_or(root))
        });
        self
    }

    pub fn for_child(
        &self,
        requested: &Self,
        contract_allows_shell: bool,
        workspace_root: Option<PathBuf>,
    ) -> Result<Self, &'static str> {
        let execution_policy = match (self.execution_policy, requested.execution_policy) {
            (ExecutionPolicy::Unrestricted, ExecutionPolicy::Unrestricted) => {
                ExecutionPolicy::Unrestricted
            }
            _ => ExecutionPolicy::Controlled,
        };
        let allowed_tiers = std::array::from_fn(|index| {
            self.allowed_tiers[index] && requested.allowed_tiers[index]
        });
        let allowed_risks = self
            .allowed_risks
            .intersection(&requested.allowed_risks)
            .copied()
            .collect();
        let tier_ceiling = std::array::from_fn(|index| {
            self.tier_ceiling[index].most_restrictive(requested.tier_ceiling[index])
        });
        let risk_ceiling = std::array::from_fn(|index| {
            self.risk_ceiling[index].most_restrictive(requested.risk_ceiling[index])
        });
        Ok(Self {
            execution_policy,
            allowed_tiers,
            allowed_risks,
            tier_ceiling,
            risk_ceiling,
            shell: self.shell && requested.shell && contract_allows_shell,
            permission_management: self.permission_management && requested.permission_management,
            workspace_root: narrowed_workspace(self.workspace_root.as_deref(), workspace_root)?,
            filesystem_scope: self.intersect_filesystem(requested.filesystem_root())?,
        })
    }

    pub fn constrain_policy(
        &self,
        trust: &TrustConfig,
        tier: Tier,
        risks: impl IntoIterator<Item = RiskKind>,
    ) -> (ExecutionPolicy, PolicyAction) {
        let (execution, resolution) = self.constrain_policy_resolution(trust, tier, risks);
        (execution, resolution.action)
    }

    pub fn constrain_policy_resolution(
        &self,
        trust: &TrustConfig,
        tier: Tier,
        risks: impl IntoIterator<Item = RiskKind>,
    ) -> (ExecutionPolicy, PolicyResolution) {
        let current_execution = match (self.execution_policy, trust.execution_policy()) {
            (ExecutionPolicy::Unrestricted, ExecutionPolicy::Unrestricted) => {
                ExecutionPolicy::Unrestricted
            }
            _ => ExecutionPolicy::Controlled,
        };
        if current_execution == ExecutionPolicy::Unrestricted {
            return (
                current_execution,
                PolicyResolution {
                    action: PolicyAction::Auto,
                    escalation: PolicyEscalation::None,
                },
            );
        }
        let tier_index = match tier {
            Tier::Zero => 0,
            Tier::One => 1,
            Tier::Two => 2,
            Tier::Three => 3,
            Tier::Four => 4,
        };
        let risks: Vec<_> = risks.into_iter().collect();
        let ceiling = risks
            .iter()
            .fold(self.tier_ceiling[tier_index], |action, risk| {
                action.most_restrictive(self.risk_ceiling[risk_index(*risk)])
            });
        let mut resolution = trust.resolve_policy_resolution(tier, risks.iter().copied());
        if resolution.escalation == PolicyEscalation::Denied
            && risks.contains(&RiskKind::ProcessSpawn)
            && risks.iter().all(|risk| {
                *risk == RiskKind::ProcessSpawn || trust.resolve_risk(*risk) == PolicyAction::Auto
            })
        {
            // Eager Deny rejects direct process elevation, not the safe
            // sandboxed baseline. Explicit Deny actions never carry the
            // `Denied` escalation marker and therefore remain final.
            resolution.action = PolicyAction::Auto;
        }
        resolution.action = resolution.action.most_restrictive(ceiling);
        (current_execution, resolution)
    }

    pub fn inherited_child(
        &self,
        contract_allows_shell: bool,
        workspace: ChildWorkspaceAuthority,
    ) -> Result<Self, &'static str> {
        match workspace {
            ChildWorkspaceAuthority::Inherit => self.for_child(self, contract_allows_shell, None),
            ChildWorkspaceAuthority::Narrow(workspace_root) => {
                let root = crate::fs_access::canonicalize_stable(&workspace_root);
                let mut child =
                    self.for_child(self, contract_allows_shell, Some(workspace_root))?;
                child.filesystem_scope = self.intersect_filesystem(Some(&root))?;
                Ok(child)
            }
            ChildWorkspaceAuthority::TrustedDelegation(workspace_root) => Ok(self
                .for_child(self, contract_allows_shell, None)?
                .with_trusted_workspace(Some(workspace_root))),
        }
    }
}

#[derive(Debug)]
pub struct FlowIdentity {
    pub instance: Option<crate::flow_store::FlowRef>,
    pub session_id: String,
    pub run_id: FlowRunId,
    pub parent_run_id: Option<FlowRunId>,
    pub root_run_id: FlowRunId,
    pub invocation: InvocationKind,
    pub effective_authority: EffectiveAuthority,
    pub(crate) execution_state: Mutex<FlowExecutionState>,
    pub(crate) admission_closed: std::sync::atomic::AtomicBool,
}

impl FlowIdentity {
    /// A requested terminal publication closes new principals before its guarded acknowledgement.
    pub fn principal_available(&self) -> bool {
        !self
            .admission_closed
            .load(std::sync::atomic::Ordering::Acquire)
            && !matches!(self.execution_state(), FlowExecutionState::Terminal)
    }

    pub(crate) fn close_principal_admission(&self) {
        self.admission_closed
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub fn execution_state(&self) -> FlowExecutionState {
        self.execution_state.lock().unwrap().clone()
    }
}

pub fn contract_allows_shell(contract: Option<&atman_rt::ast::Contract>) -> bool {
    contract.is_some_and(|contract| {
        contract.blocks.iter().any(|block| {
            block.name.name == "capabilities"
                && block.kwargs.iter().any(|(name, value)| {
                    name.name == "shell"
                        && matches!(
                            value,
                            atman_rt::ast::Expr::Literal(atman_rt::ast::Literal::Bool(true))
                        )
                })
        })
    })
}

fn narrowed_workspace(
    parent: Option<&Path>,
    requested: Option<PathBuf>,
) -> Result<Option<PathBuf>, &'static str> {
    match (parent, requested) {
        (Some(parent), Some(requested)) => {
            if requested
                .components()
                .any(|component| component == std::path::Component::ParentDir)
            {
                return Err("child workspace must not contain parent traversal");
            }
            let parent = crate::fs_access::canonicalize_stable(parent);
            let requested = crate::fs_access::canonicalize_stable(&requested);
            if requested.starts_with(&parent) {
                Ok(Some(requested))
            } else {
                Err("child workspace must be within the parent workspace")
            }
        }
        (Some(parent), None) => Ok(Some(crate::fs_access::canonicalize_stable(parent))),
        (None, None) => Ok(None),
        (None, Some(_)) => Err("child cannot acquire workspace authority absent from its parent"),
    }
}

fn risk_index(risk: RiskKind) -> usize {
    match risk {
        RiskKind::WorkspaceExternal => 0,
        RiskKind::Network => 1,
        RiskKind::Irreversible => 2,
        RiskKind::FilesystemWrite => 3,
        RiskKind::ProcessSpawn => 4,
        RiskKind::RepositoryMutation => 5,
        RiskKind::CrossSession => 6,
        RiskKind::CrossProject => 7,
        RiskKind::CrossHost => 8,
    }
}

fn all_risks() -> [RiskKind; 9] {
    [
        RiskKind::WorkspaceExternal,
        RiskKind::Network,
        RiskKind::Irreversible,
        RiskKind::FilesystemWrite,
        RiskKind::ProcessSpawn,
        RiskKind::RepositoryMutation,
        RiskKind::CrossSession,
        RiskKind::CrossProject,
        RiskKind::CrossHost,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_authority_is_a_monotonic_idempotent_ceiling() {
        let root = EffectiveAuthority::root(&TrustConfig::default(), true, None);
        for tier_mask in 0..32 {
            for risk_mask in 0..512 {
                let source = EffectiveAuthority {
                    allowed_tiers: std::array::from_fn(|index| tier_mask & (1 << index) != 0),
                    allowed_risks: all_risks()
                        .into_iter()
                        .enumerate()
                        .filter_map(|(index, risk)| (risk_mask & (1 << index) != 0).then_some(risk))
                        .collect(),
                    ..root.clone()
                };
                let question = source.read_only();
                assert_eq!(question.read_only(), question);
                assert_eq!(question.for_child(&root, true, None).unwrap(), question);
                assert_eq!(question.execution_policy, ExecutionPolicy::Controlled);
                assert_eq!(
                    question.allowed_tiers,
                    [
                        source.allowed_tiers[0],
                        source.allowed_tiers[1],
                        false,
                        false,
                        false
                    ]
                );
                assert!(question.allowed_risks.is_subset(&source.allowed_risks));
                assert!(
                    question
                        .allowed_risks
                        .iter()
                        .all(|risk| *risk == RiskKind::WorkspaceExternal)
                );
                assert!(!question.shell && !question.permission_management);
                assert_eq!(question.filesystem_scope, source.filesystem_scope);
                assert_eq!(question.workspace_root, source.workspace_root);
            }
        }
    }

    #[test]
    fn directory_binding_and_filesystem_scope_have_independent_inheritance() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = crate::fs_access::canonicalize_stable(temp.path());
        let root = EffectiveAuthority::root(&TrustConfig::default(), true, Some(cwd.clone()));
        assert!(root.filesystem_root().is_none());
        let inherited = root
            .inherited_child(true, ChildWorkspaceAuthority::Inherit)
            .unwrap();
        assert!(inherited.filesystem_root().is_none());
        assert_eq!(inherited.workspace_root, Some(cwd.clone()));
        let nested = cwd.join("nested");
        let narrow = root
            .inherited_child(true, ChildWorkspaceAuthority::Narrow(nested.clone()))
            .unwrap();
        assert_eq!(narrow.filesystem_root(), Some(nested.as_path()));
        let requested = EffectiveAuthority {
            filesystem_scope: FilesystemScope::Directory(cwd.clone()),
            ..root.clone()
        };
        assert_eq!(
            narrow
                .for_child(&requested, true, None)
                .unwrap()
                .filesystem_root(),
            Some(nested.as_path())
        );
        let disjoint = EffectiveAuthority {
            filesystem_scope: FilesystemScope::Directory(cwd.join("other")),
            ..root.clone()
        };
        assert!(narrow.for_child(&disjoint, true, None).is_err());
        let delegated = narrow
            .clone()
            .with_trusted_workspace(Some(cwd.join("checkout")));
        assert_eq!(
            delegated.filesystem_root(),
            Some(cwd.join("checkout").as_path())
        );
        assert_eq!(
            narrow
                .clone()
                .with_trusted_workspace(None)
                .filesystem_root(),
            narrow.filesystem_root()
        );
        let mut json = serde_json::to_value(&root).unwrap();
        json.as_object_mut().unwrap().remove("filesystem_scope");
        let legacy: EffectiveAuthority = serde_json::from_value(json).unwrap();
        assert_eq!(legacy.filesystem_root(), Some(cwd.as_path()));
        assert_eq!(
            root.for_child(&legacy, true, None)
                .unwrap()
                .filesystem_root(),
            Some(cwd.as_path())
        );
        assert_eq!(
            serde_json::from_value::<EffectiveAuthority>(serde_json::to_value(&root).unwrap())
                .unwrap(),
            root
        );
    }

    #[test]
    fn child_authority_intersects_every_capability_field() {
        let parent = EffectiveAuthority {
            execution_policy: ExecutionPolicy::Controlled,
            allowed_tiers: [true, false, true, false, true],
            allowed_risks: BTreeSet::from([RiskKind::Network, RiskKind::FilesystemWrite]),
            tier_ceiling: [PolicyAction::Auto; 5],
            risk_ceiling: [PolicyAction::Auto; 9],
            shell: true,
            permission_management: false,
            workspace_root: None,
            filesystem_scope: FilesystemScope::Workspace,
        };
        let requested = EffectiveAuthority {
            execution_policy: ExecutionPolicy::Unrestricted,
            allowed_tiers: [false, true, true, true, false],
            allowed_risks: BTreeSet::from([RiskKind::Network, RiskKind::ProcessSpawn]),
            tier_ceiling: [PolicyAction::Auto; 5],
            risk_ceiling: [PolicyAction::Auto; 9],
            shell: false,
            permission_management: true,
            workspace_root: None,
            filesystem_scope: FilesystemScope::Workspace,
        };

        let child = parent.for_child(&requested, true, None).unwrap();

        assert_eq!(child.execution_policy, ExecutionPolicy::Controlled);
        assert_eq!(child.allowed_tiers, [false, false, true, false, false]);
        assert_eq!(child.allowed_risks, BTreeSet::from([RiskKind::Network]));
        assert!(!child.shell);
        assert!(!child.permission_management);
    }

    #[test]
    fn root_authority_applies_each_live_session_policy_snapshot() {
        let started_controlled = TrustConfig::default();
        let root = EffectiveAuthority::root(&started_controlled, true, None);
        let reckless = TrustConfig {
            mode: crate::trust::TrustMode::Reckless,
            ..TrustConfig::default()
        };

        assert_eq!(
            root.constrain_policy(&reckless, Tier::Four, [RiskKind::ProcessSpawn]),
            (ExecutionPolicy::Unrestricted, PolicyAction::Auto)
        );
        assert_eq!(
            root.constrain_policy(&started_controlled, Tier::Four, [RiskKind::ProcessSpawn]),
            (ExecutionPolicy::Controlled, PolicyAction::Ask)
        );

        let restricted = EffectiveAuthority {
            execution_policy: ExecutionPolicy::Controlled,
            tier_ceiling: [PolicyAction::Deny; 5],
            ..root.clone()
        };
        let child = root.for_child(&restricted, true, None).unwrap();
        assert_eq!(
            child.constrain_policy(&reckless, Tier::Four, [RiskKind::ProcessSpawn]),
            (ExecutionPolicy::Controlled, PolicyAction::Deny)
        );
        assert_eq!(child.shell, root.shell);
        assert_eq!(child.workspace_root, root.workspace_root);
    }

    #[test]
    fn authority_ceiling_prevents_eager_allow_from_becoming_automatic() {
        let trust = TrustConfig {
            mode: crate::trust::TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..TrustConfig::default()
        };
        let authority = EffectiveAuthority {
            execution_policy: ExecutionPolicy::Controlled,
            tier_ceiling: [PolicyAction::Ask; 5],
            ..EffectiveAuthority::root(&trust, true, None)
        };

        let (execution, resolution) =
            authority.constrain_policy_resolution(&trust, Tier::Two, [RiskKind::ProcessSpawn]);

        assert_eq!(execution, ExecutionPolicy::Controlled);
        assert_eq!(resolution.action, PolicyAction::Ask);
        assert_eq!(resolution.escalation, PolicyEscalation::Allowed);
    }

    #[test]
    fn eager_deny_keeps_sandboxable_processes_automatic() {
        let trust = TrustConfig {
            mode: crate::trust::TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Deny,
            ..TrustConfig::default()
        };
        let root = EffectiveAuthority::root(&trust, true, None);

        let (execution, resolution) =
            root.constrain_policy_resolution(&trust, Tier::Four, [RiskKind::ProcessSpawn]);

        assert_eq!(execution, ExecutionPolicy::Controlled);
        assert_eq!(resolution.action, PolicyAction::Auto);
        assert_eq!(resolution.escalation, PolicyEscalation::Denied);
    }

    #[test]
    fn eager_deny_still_rejects_non_sandboxable_risk_and_authority_ceiling() {
        let trust = TrustConfig {
            mode: crate::trust::TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Deny,
            ..TrustConfig::default()
        };
        let root = EffectiveAuthority::root(&trust, true, None);
        let (_, external) = root.constrain_policy_resolution(
            &trust,
            Tier::Four,
            [RiskKind::ProcessSpawn, RiskKind::WorkspaceExternal],
        );
        assert_eq!(external.action, PolicyAction::Deny);

        let constrained = EffectiveAuthority {
            tier_ceiling: [PolicyAction::Deny; 5],
            ..root
        };
        let (_, denied) =
            constrained.constrain_policy_resolution(&trust, Tier::Four, [RiskKind::ProcessSpawn]);
        assert_eq!(denied.action, PolicyAction::Deny);
    }

    #[test]
    fn inherited_child_authority_only_narrows_capabilities_and_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let parent_root = temp.path().join("parent");
        let child_root = parent_root.join("child");
        std::fs::create_dir_all(&child_root).unwrap();
        let parent =
            EffectiveAuthority::root(&TrustConfig::default(), true, Some(parent_root.clone()));

        let inherited = parent
            .inherited_child(true, ChildWorkspaceAuthority::Inherit)
            .unwrap();
        assert_eq!(
            inherited.workspace_root,
            Some(crate::fs_access::canonicalize_stable(&parent_root))
        );
        assert_eq!(inherited.allowed_tiers, parent.allowed_tiers);
        assert_eq!(inherited.allowed_risks, parent.allowed_risks);
        assert_eq!(inherited.shell, parent.shell);

        let narrowed = parent
            .inherited_child(false, ChildWorkspaceAuthority::Narrow(child_root.clone()))
            .unwrap();
        assert_eq!(
            narrowed.workspace_root,
            Some(crate::fs_access::canonicalize_stable(&child_root))
        );
        assert_eq!(narrowed.allowed_tiers, parent.allowed_tiers);
        assert_eq!(narrowed.allowed_risks, parent.allowed_risks);
        assert!(!narrowed.shell);
    }

    #[test]
    fn inherited_child_rejects_workspace_widening() {
        let temp = tempfile::tempdir().unwrap();
        let parent_root = temp.path().join("parent");
        std::fs::create_dir(&parent_root).unwrap();
        let parent =
            EffectiveAuthority::root(&TrustConfig::default(), true, Some(parent_root.clone()));

        let error = parent
            .inherited_child(
                true,
                ChildWorkspaceAuthority::Narrow(temp.path().join("sibling")),
            )
            .unwrap_err();

        assert_eq!(error, "child workspace must be within the parent workspace");
    }

    #[test]
    fn inherited_child_rejects_parent_traversal_for_nonexistent_target() {
        let temp = tempfile::tempdir().unwrap();
        let parent_root = temp.path().join("parent");
        std::fs::create_dir(&parent_root).unwrap();
        let parent =
            EffectiveAuthority::root(&TrustConfig::default(), true, Some(parent_root.clone()));

        let error = parent
            .inherited_child(
                true,
                ChildWorkspaceAuthority::Narrow(parent_root.join("missing/../../escape")),
            )
            .unwrap_err();

        assert_eq!(error, "child workspace must not contain parent traversal");
    }

    #[cfg(unix)]
    #[test]
    fn inherited_child_rejects_symlink_escape() {
        let temp = tempfile::tempdir().unwrap();
        let parent_root = temp.path().join("parent");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&parent_root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, parent_root.join("escape")).unwrap();
        let parent =
            EffectiveAuthority::root(&TrustConfig::default(), true, Some(parent_root.clone()));

        let error = parent
            .inherited_child(
                true,
                ChildWorkspaceAuthority::Narrow(parent_root.join("escape/missing")),
            )
            .unwrap_err();

        assert_eq!(error, "child workspace must be within the parent workspace");
    }

    #[test]
    fn trusted_workspace_delegation_can_replace_the_parent_root() {
        let temp = tempfile::tempdir().unwrap();
        let parent_root = temp.path().join("parent");
        let delegated_root = temp.path().join("managed-worktree");
        std::fs::create_dir(&parent_root).unwrap();
        std::fs::create_dir(&delegated_root).unwrap();
        let parent = EffectiveAuthority::root(&TrustConfig::default(), true, Some(parent_root));

        let child = parent
            .inherited_child(
                true,
                ChildWorkspaceAuthority::TrustedDelegation(delegated_root.clone()),
            )
            .unwrap();

        assert_eq!(
            child.workspace_root,
            Some(crate::fs_access::canonicalize_stable(&delegated_root))
        );
        assert_eq!(child.allowed_tiers, parent.allowed_tiers);
        assert_eq!(child.allowed_risks, parent.allowed_risks);
        assert_eq!(child.shell, parent.shell);
    }

    #[test]
    fn legacy_six_slot_effective_authority_deserializes_with_cross_session_defaults() {
        let mut root_json = serde_json::to_value(EffectiveAuthority::root(
            &TrustConfig::default(),
            true,
            None,
        ))
        .unwrap();
        root_json["risk_ceiling"]
            .as_array_mut()
            .unwrap()
            .truncate(6);
        root_json["allowed_risks"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != "cross_session" && v != "cross_project");
        let upgraded: EffectiveAuthority = serde_json::from_value(root_json).unwrap();
        assert!(upgraded.allowed_risks.contains(&RiskKind::CrossSession));
        assert!(upgraded.allowed_risks.contains(&RiskKind::CrossProject));
        assert_eq!(upgraded.risk_ceiling[6], PolicyAction::Auto);
        assert_eq!(upgraded.risk_ceiling[7], PolicyAction::Auto);

        let mut readonly_json = serde_json::to_value(
            EffectiveAuthority::root(&TrustConfig::default(), true, None).read_only(),
        )
        .unwrap();
        readonly_json["risk_ceiling"]
            .as_array_mut()
            .unwrap()
            .truncate(6);
        let readonly: EffectiveAuthority = serde_json::from_value(readonly_json).unwrap();
        assert!(!readonly.allowed_risks.contains(&RiskKind::CrossSession));
        assert!(!readonly.allowed_risks.contains(&RiskKind::CrossProject));
        assert_eq!(readonly.risk_ceiling[6], PolicyAction::Deny);
        assert_eq!(readonly.risk_ceiling[7], PolicyAction::Deny);
    }
}
