package main

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
)

const mobileModelQuery = "provider.models.query"

type mobileModelListParams struct {
	SessionID         string `json:"sessionId"`
	ProjectID         string `json:"projectId"`
	EndpointID        string `json:"endpointId"`
	WorkspaceRootHash string `json:"workspaceRootHash"`
	WorkspaceRoot     string `json:"workspaceRoot"`
	ExecutionTargetID string `json:"executionTargetId"`
	Refresh           bool   `json:"refresh"`
}

type mobileModelTarget struct {
	ProviderID string `json:"providerId"`
	ModelID    string `json:"modelId"`
}

type mobileModelQueryParams struct {
	SelectableOnly bool               `json:"selectableOnly"`
	Limit          int                `json:"limit"`
	After          *mobileModelTarget `json:"after,omitempty"`
}

type mobileModelPage struct {
	Models []struct {
		ProviderID   string `json:"providerId"`
		ProviderName string `json:"providerName"`
		Model        struct {
			ID       string `json:"id"`
			Name     string `json:"name"`
			Metadata struct {
				ServiceTier *mobileServiceTier `json:"serviceTier"`
				Reasoning   *mobileReasoning   `json:"reasoning"`
			} `json:"metadata"`
		} `json:"model"`
	} `json:"models"`
	Next *mobileModelTarget `json:"next"`
}

type mobileModel struct {
	ID          string             `json:"id"`
	Name        string             `json:"name"`
	ServiceTier *mobileServiceTier `json:"serviceTier,omitempty"`
	Reasoning   *mobileReasoning   `json:"reasoning,omitempty"`
}

type mobileReasoning struct {
	Supported bool     `json:"supported"`
	Effort    string   `json:"effort,omitempty"`
	Options   []string `json:"effortOptions,omitempty"`
}

func (reasoning *mobileReasoning) project() *mobileReasoning {
	if reasoning == nil || !reasoning.Supported {
		return nil
	}
	visible := &mobileReasoning{Supported: true}
	for _, option := range reasoning.Options {
		if mobileReasoningKnown(option) && !slices.Contains(visible.Options, option) {
			visible.Options = append(visible.Options, option)
		}
	}
	if slices.Contains(visible.Options, reasoning.Effort) {
		visible.Effort = reasoning.Effort
	}
	if len(visible.Options) == 0 {
		return nil
	}
	return visible
}

type mobileServiceTier struct {
	Supported bool     `json:"supported"`
	Default   string   `json:"default,omitempty"`
	Options   []string `json:"options,omitempty"`
}

func mobileServiceTierKnown(tier string) bool {
	switch tier {
	case "default", "priority", "auto", "flex":
		return true
	default:
		return false
	}
}

func (tier *mobileServiceTier) project() *mobileServiceTier {
	if tier == nil || !tier.Supported {
		return nil
	}
	visible := &mobileServiceTier{Supported: true}
	for _, option := range tier.Options {
		if mobileServiceTierKnown(option) && !slices.Contains(visible.Options, option) {
			visible.Options = append(visible.Options, option)
		}
	}
	if len(visible.Options) == 0 {
		return nil
	}
	if slices.Contains(visible.Options, tier.Default) {
		visible.Default = tier.Default
	}
	return visible
}

type mobileModelProvider struct {
	ID              string        `json:"id"`
	Name            string        `json:"name"`
	Enabled         bool          `json:"enabled"`
	Status          string        `json:"status"`
	EnabledModelIDs []string      `json:"enabledModelIds"`
	Models          []mobileModel `json:"models"`
}

const (
	mobilePermissionPresetCapability = "permission_preset_read_v1"
	mobileNativePermissionGet        = "session.permission.get"
)

type mobileModelList struct {
	Providers        []mobileModelProvider    `json:"providers"`
	Selection        *mobileModelSelection    `json:"selection,omitempty"`
	PermissionPreset string                   `json:"permissionPreset,omitempty"`
	Permission       *mobilePermissionOptions `json:"permission,omitempty"`
	Goal             *mobileGoalState         `json:"goal,omitempty"`
}

var errMobileModelCatalog = errors.New("The model list is unavailable on this host.")

func (b *mobileBusiness) modelList(ctx context.Context, raw json.RawMessage) (mobileModelList, error) {
	var params mobileModelListParams
	if err := readMobileParams(raw, &params); err != nil {
		return mobileModelList{}, err
	}
	if params.EndpointID != "" && params.EndpointID != b.endpointID || params.WorkspaceRoot != "" || params.ExecutionTargetID != "" ||
		params.SessionID != "" && (b.active == nil || b.active.SessionID != params.SessionID) {
		return mobileModelList{}, errMobileDirectoryParams
	}
	readSelection := params.SessionID != "" && (b.control(mobileModelSelectCapability) || b.eligibility != nil && b.input != nil)
	if readSelection && b.historyAuthorize(ctx) != nil {
		return mobileModelList{}, errMobileModelDenied
	}
	workspace := params.WorkspaceRootHash
	if params.ProjectID != "" {
		project := strings.TrimPrefix(params.ProjectID, b.endpointID+":")
		if project == "" || workspace != "" && workspace != project {
			return mobileModelList{}, errMobileDirectoryParams
		}
		workspace = project
	}
	if workspace != "" && b.directory.workspace[workspace] == "" {
		if _, err := b.directory.workspaces(ctx, mobileCatalogWindow{Limit: mobileCatalogLimit}); err != nil {
			return mobileModelList{}, err
		}
		if b.directory.workspace[workspace] == "" {
			return mobileModelList{}, errMobileWorkspaceRefresh
		}
	}
	list := mobileModelList{Providers: []mobileModelProvider{}}
	query := mobileModelQueryParams{SelectableOnly: true, Limit: 128}
	positions := make(map[string]int)
	seen := make(map[mobileModelTarget]bool)
	for range 8 {
		var page mobileModelPage
		if err := b.call(ctx, mobileModelQuery, query, &page); err != nil {
			return mobileModelList{}, err
		}
		if page.Models == nil {
			return mobileModelList{}, errMobileModelCatalog
		}
		for _, row := range page.Models {
			key := mobileModelTarget{row.ProviderID, row.Model.ID}
			if strings.TrimSpace(key.ProviderID) == "" || strings.TrimSpace(key.ModelID) == "" ||
				strings.TrimSpace(row.ProviderName) == "" || strings.TrimSpace(row.Model.Name) == "" || seen[key] {
				return mobileModelList{}, errMobileModelCatalog
			}
			seen[key] = true
			if b.eligibility != nil && !b.eligibility.allowsModel(key.ProviderID, key.ModelID) {
				continue
			}
			index, found := positions[row.ProviderID]
			if !found {
				index = len(list.Providers)
				positions[row.ProviderID] = index
				list.Providers = append(list.Providers, mobileModelProvider{ID: row.ProviderID, Name: row.ProviderName, Enabled: true, Status: "connected"})
			}
			provider := &list.Providers[index]
			provider.EnabledModelIDs = append(provider.EnabledModelIDs, row.Model.ID)
			model := mobileModel{ID: row.Model.ID, Name: row.Model.Name, ServiceTier: row.Model.Metadata.ServiceTier.project()}
			if b.control(mobileCreatePreferencesCapability) && params.SessionID == "" {
				model.Reasoning = row.Model.Metadata.Reasoning.project()
			}
			provider.Models = append(provider.Models, model)
		}
		if page.Next == nil {
			if readSelection {
				selected, err := b.adoptedModel(ctx, b.active.v4MobileTarget, nil)
				if err != nil {
					return mobileModelList{}, errMobileModelCatalog
				}
				if selected != nil && (b.eligibility == nil || b.eligibility.allowsModel(selected.ProviderID, selected.ModelID) || b.readOnly && b.eligibility.ProviderID == selected.ProviderID) {
					list.Selection = selected
				}
			}
			if params.SessionID != "" && (b.control(mobilePermissionPresetCapability) || b.control(mobilePermissionUpdateCapability)) {
				if b.historyAuthorize(ctx) != nil {
					return mobileModelList{}, errMobileControlDenied
				}
				state, err := b.readPermission(ctx)
				if b.historyAuthorize(ctx) != nil {
					return mobileModelList{}, errMobileControlDenied
				}
				if err == nil {
					list.PermissionPreset = state.Policy.Preset
					if b.control(mobilePermissionUpdateCapability) {
						options := b.permissionOptions(state)
						list.Permission = &options
					}
				}
			}
			if params.SessionID != "" && b.control(mobileGoalCapability) {
				if b.historyAuthorize(ctx) != nil {
					return mobileModelList{}, errMobileControlDenied
				}
				list.Goal, _ = b.readGoal(ctx)
				if b.historyAuthorize(ctx) != nil {
					return mobileModelList{}, errMobileControlDenied
				}
			}
			return list, nil
		}
		if page.Next.ProviderID == "" || query.After != nil && *page.Next == *query.After {
			return mobileModelList{}, errMobileModelCatalog
		}
		query.After = page.Next
	}
	return mobileModelList{}, errMobileModelCatalog
}
