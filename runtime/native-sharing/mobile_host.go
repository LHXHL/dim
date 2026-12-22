package main

import (
	"context"
	"errors"
)

func probeMobileBackend(ctx context.Context, endpoint string) (bool, bool) {
	probe, cancel := context.WithTimeout(ctx, accountCheckTimeout)
	defer cancel()
	backend, err := openMobileBackend(probe, mobileBackendDialer(probe, endpoint), nil)
	if err != nil {
		return false, false
	}
	backend.conn.Close()
	return true, backend.mobileRead
}

func mountMobileHostTicket(lifetime, startup context.Context, dir, owner string, t accountTicket, login accountOwner, peers *accountPeers, plugin *mobileHostProcess) error {
	source := ordinarySource
	if t.ClientPolicy != nil {
		source = restrictedSource
	}
	key, err := deviceExchangeKey(dir)
	if err != nil {
		return err
	}
	mobile, err := mountMobileRelay(startup, t, key)
	if err != nil {
		return err
	}
	authorize := func(ctx context.Context, admitted bool) error {
		check, cancel := context.WithTimeout(ctx, accountCheckTimeout)
		defer cancel()
		receiver, err := currentHostReceiver(check, dir, owner, t, login, admitted)
		if err != nil {
			return err
		}
		if receiver != accountReceiverMobile {
			return errors.New("mobile ticket receiver changed")
		}
		return nil
	}
	mobile.allowInput = t.ClientPolicy == nil || t.ClientPolicy.Name == iosStorePolicy
	ctx, stop := context.WithCancel(lifetime)
	link := &linkHost{stop: stop, done: make(chan struct{})}
	peer := accountPeer{link: link, mobile: mobile, owner: owner, computer: t.ComputerID, generation: t.Generation, clientID: t.ClientDeviceID, ticket: t.ID, expires: t.ExpiresAt}
	if !peers.stage(t.AuthorizedClientID, peer) {
		stop()
		mobile.socket.Close()
		return errors.New("mobile grant is confirming another connection")
	}
	go func() {
		defer close(link.done)
		defer stop()
		link.err = mobile.serve(ctx, func(ctx context.Context) error {
			return authorize(ctx, false)
		}, func(open context.Context) (*mobileRelayBusiness, error) {
			return plugin.open(open, ctx, mobilePluginOpen{
				AccountID: t.AccountID, ComputerID: t.ComputerID, DeviceID: t.ClientDeviceID,
				GrantID: t.AuthorizedClientID, Generation: t.Generation, Source: source, Input: mobile.pairedInput,
				Controls: mobile.pairedControls,
			}, func(check context.Context, write bool) (mobileAdmissionReply, error) {
				if err := ctx.Err(); err != nil {
					return mobileAdmissionReply{}, err
				}
				check, cancel := context.WithCancel(check)
				defer cancel()
				stop := context.AfterFunc(ctx, cancel)
				defer stop()
				if err := authorize(check, true); err != nil {
					return mobileAdmissionReply{}, err
				}
				if t.ClientPolicy == nil {
					return mobileAdmissionReply{}, nil
				}
				if write {
					eligible, err := readIOSMobileEligibility(check, dir, owner, t)
					if err != nil {
						return mobileAdmissionReply{}, err
					}
					return mobileAdmissionReply{Eligibility: &eligible}, nil
				}
				return mobileAdmissionReply{Eligibility: &accountIOSEligibility{
					Owner: owner, ProviderID: iosProviderID, ClientPolicy: *t.ClientPolicy, AllowedModels: []string{},
				}}, nil
			})
		}, func(firstPing func() error) error {
			return peers.promote(t.AuthorizedClientID, peer, firstPing)
		})
	}()
	return nil
}
